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
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.local/lib/tla2tools.jar')))
SPEC = 'InPlaceVersions'
CASES = {
    'safe_undo': None,
    'safe_redo': None,
    'bad_drop_early': 'NoDropWhileNeeded',
    'bad_install_early': 'NoInstallWhileNeeded',
    'bad_read_home_old': 'SnapshotReadsCorrect',
    'bad_late_register': 'CurrentReadsCorrect',
    'bad_redo_flip_nonatomic': 'CurrentReadsCorrect',
    'bad_recover_older': 'RecoveryCommitted',
    'bad_abort_leaves_entry': 'SnapshotReadsCorrect',
    'bad_ignore_gc_pin_undo': 'NoDropWhileNeeded',
    'bad_ignore_gc_pin_redo': 'NoInstallWhileNeeded',
    'witness_old_read_from_store_undo': 'NoOldStoreRead',
    'witness_old_read_from_store_redo': 'NoOldStoreRead',
    'witness_redo_late_install': 'NoLateInstall',
    'witness_redo_replay': 'NoReplay',
    'witness_undo_rollback': 'NoRollback',
}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, invariant in CASES.items():
        with tempfile.TemporaryDirectory(prefix='inplace-versions-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx4g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '8', '-metadir', tmp, '-config', case + '.cfg',
                   SPEC + '.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=1800)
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
    sources = [HERE/(SPEC+'.tla'), HERE/'check.py', HERE/'README.md', *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java','-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
              text=True).stdout, 'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
    (evidence/'checks.json').write_text(json.dumps(report, indent=2)+'\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
