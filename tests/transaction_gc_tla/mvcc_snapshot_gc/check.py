#!/usr/bin/env python3
"""Run exhaustive TLC checks; negative controls and witnesses must violate their named
invariant (or temporal property)."""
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
SPEC = 'MvccSnapshotGc'
# case -> None (all checks hold) | ('invariant', name) | ('property', name)
CASES = {
    'safe_zero': None,
    'safe_undo': None,
    'safe_redo': None,
    'live_zero': None,
    'live_redo': None,
    'bad_capture_pending_zero': ('invariant', 'NoLiveReclaimed'),
    'bad_capture_pending_undo': ('invariant', 'NoLiveReclaimed'),
    'bad_capture_pending_redo': ('invariant', 'MarkerReadsCut'),
    'bad_reclaim_ignores_snapshots': ('invariant', 'SnapshotSafe'),
    'bad_reclaim_ignores_snapshots_undo': ('invariant', 'SnapshotSafe'),
    'bad_keep_collected_history': ('invariant', 'RebaseValid'),
    'bad_rebase_with_snapshots': ('invariant', 'SnapshotReadable'),
    'bad_reclaim_uninstalled_redo': ('invariant', 'NoInstallIntoReclaimed'),
    'bad_no_read_validation': ('invariant', 'NoLiveReclaimed'),
    'bad_no_read_validation_undo': ('invariant', 'NoLiveReclaimed'),
    'bad_old_barrier_live': ('property', 'Progress'),
    'witness_scan_old_snapshot': ('invariant', 'NoScanWithOldSnapshot'),
    'witness_scan_pending': ('invariant', 'NoScanWithPending'),
    'witness_reclaim_with_snapshot': ('invariant', 'NoReclaimWithSnapshot'),
}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def trace_length(stdout):
    states = re.findall(r'^State (\d+):', stdout, re.M)
    return max(int(s) for s in states) if states else None

def main():
    only = set(sys.argv[1:])
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, expected in CASES.items():
        if only and case not in only:
            continue
        with tempfile.TemporaryDirectory(prefix='mvcc-snapshot-gc-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx6g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', 'auto', '-metadir', tmp, '-config', case + '.cfg',
                   SPEC + '.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=3600)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, '
                           r'([\d,]+) states left on queue', run.stdout)
        if expected is None:
            ok = run.returncode == 0 and 'No error has been found' in run.stdout
        elif expected[0] == 'invariant':
            ok = run.returncode == 12 and f'Invariant {expected[1]} is violated' in run.stdout
        else:
            ok = run.returncode == 13 and 'Temporal properties were violated' in run.stdout
        results.append({'case': case, 'expected': expected, 'exit_code': run.returncode,
                        'passed': ok, 'trace_states': None if expected is None
                        else trace_length(run.stdout),
                        'counts': dict(zip(['generated', 'distinct', 'queued'],
                                           [int(v.replace(',', '')) for v in counts.groups()]))
                        if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not ok:
            print(run.stdout[-5000:], flush=True)
    if not only:
        sources = [HERE / (SPEC + '.tla'), HERE / 'check.py', *sorted(HERE.glob('*.cfg'))]
        report = {'java': subprocess.run(['java', '-version'], stdout=subprocess.PIPE,
                                         stderr=subprocess.STDOUT, text=True).stdout,
                  'jar': str(JAR), 'jar_sha256': sha(JAR),
                  'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
        (evidence / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
