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
V1 = 'InPlaceVersions'
V2 = 'InPlaceMvcc'
V3 = 'InPlaceMvccRedo'
V4 = 'InPlaceMvccGuard'
# case -> (spec, invariant TLC must report violated; None: must pass)
CASES = {
    'safe_undo': (V1, None),
    'safe_redo': (V1, None),
    'bad_drop_early': (V1, 'NoDropWhileNeeded'),
    'bad_install_early': (V1, 'NoInstallWhileNeeded'),
    'bad_read_home_old': (V1, 'SnapshotReadsCorrect'),
    'bad_late_register': (V1, 'CurrentReadsCorrect'),
    'bad_redo_flip_nonatomic': (V1, 'CurrentReadsCorrect'),
    'bad_recover_older': (V1, 'RecoveryCommitted'),
    'bad_abort_leaves_entry': (V1, 'SnapshotReadsCorrect'),
    'bad_ignore_gc_pin_undo': (V1, 'NoDropWhileNeeded'),
    'bad_ignore_gc_pin_redo': (V1, 'NoInstallWhileNeeded'),
    'witness_old_read_from_store_undo': (V1, 'NoOldStoreRead'),
    'witness_old_read_from_store_redo': (V1, 'NoOldStoreRead'),
    'witness_redo_late_install': (V1, 'NoLateInstall'),
    'witness_redo_replay': (V1, 'NoReplay'),
    'witness_undo_rollback': (V1, 'NoRollback'),
    # Two sources (Undo + MVCC). `mvcc_*` cases record the findings: the
    # code's rules violate snapshot reads after a full rebase (twice) and the
    # GC marker's E read. Controls and witnesses flip one code rule with no
    # rebase (where the code's rules hold); `safe_mvcc_adopt`/`_register_oop`
    # add the suggested fixes (README, "Two sources").
    'mvcc_code_rebase_stale_read': (V2, 'SnapshotReadsCorrect'),
    'mvcc_code_domain_baseline_stale_read': (V2, 'SnapshotReadsCorrect'),
    'mvcc_code_gc_marker_stale': (V2, 'GcMarkerReadsCorrect'),
    'mvcc_adopt_gc_marker_stale': (V2, 'GcMarkerReadsCorrect'),
    'safe_mvcc_code_no_rebase': (V2, None),
    'safe_mvcc_adopt': (V2, None),
    'safe_mvcc_register_oop': (V2, None),
    'safe_mvcc_register_oop_deep': (V2, None),
    'bad_mvcc_no_freeze': (V2, 'InHomeEntryMatchesHome'),
    'bad_mvcc_domains_win_tie': (V2, 'SnapshotReadsCorrect'),
    'bad_mvcc_baseline_zero': (V2, 'SnapshotReadsCorrect'),
    'bad_mvcc_cert_store_only': (V2, 'CertificationSound'),
    'bad_mvcc_release_with_domains': (V2, 'NothingNeededReleased'),
    'redundant_mvcc_release_above_horizon': (V2, None),
    'redundant_mvcc_domains_win_tie': (V2, None),
    'witness_mvcc_domains_read_with_store': (V2, 'NoDomainsReadWithStore'),
    'witness_mvcc_frozen_old_read': (V2, 'NoFrozenOldRead'),
    'witness_mvcc_conflict_via_domains': (V2, 'NoDomainsOnlyConflict'),
    'witness_mvcc_rollback': (V2, 'NoRollback'),
    # Redo + MVCC (step 6b), modelled before implementation. The safe cases use
    # the 6b rules (README, "Redo + MVCC"); `redo_mvcc_code_*` records a rule of
    # the existing code that 6b must change.
    'safe_redo_mvcc': (V3, None),
    'safe_redo_mvcc_deep': (V3, None),
    'redo_mvcc_code_marker_not_visible': (V3, 'GcMarkerReadsCorrect'),
    'bad_redo_install_ignores_snapshots': (V3, 'NothingNeededReleased'),
    'bad_redo_install_ignores_e_pin': (V3, 'GcMarkerReadsCorrect'),
    'bad_redo_install_after_oop': (V3, 'InHomeEntryMatchesHome'),
    'bad_redo_cert_ignores_uninstalled': (V3, 'CertificationSound'),
    'bad_redo_replay_oldest': (V3, 'RecoveryCommitted'),
    'bad_redo_replay_ignores_record': (V3, 'RecoveryCommitted'),
    'bad_redo_marker_reads_home': (V3, 'GcMarkerReadsCorrect'),
    'bad_redo_no_freeze': (V3, 'InHomeEntryMatchesHome'),
    'bad_redo_after_baseline_zero': (V3, 'SnapshotReadsCorrect'),
    'bad_redo_unlimited_release': (V3, 'NothingNeededReleased'),
    'bad_redo_abort_flips_head': (V3, 'InHomeEntryMatchesHome'),
    'bad_redo_no_domain_baseline': (V3, 'SnapshotReadsCorrect'),
    'witness_redo_mvcc_uninstalled_read': (V3, 'NoUninstalledRead'),
    'witness_redo_mvcc_partial_install': (V3, 'NoPartialInstall'),
    'witness_redo_mvcc_oop_over_uninstalled': (V3, 'NoOopOverUninst'),
    'witness_redo_mvcc_replay': (V3, 'NoReplay'),
    'witness_redo_mvcc_replay_skipped': (V3, 'NoReplaySkip'),
    'witness_redo_mvcc_marker_uninstalled': (V3, 'NoMarkerUninst'),
    'witness_redo_mvcc_conflict_uninstalled': (V3, 'NoConflictUninst'),
    # Undo + MVCC as implemented (7d1b50d61e, ba81073f58): relocation and the
    # marker's NotVisible fallback guard. `guard_*` record the code's behaviour
    # under a full rebase while an E pin is held, and the rejected clamp rule.
    'safe_guard_no_rebase': (V4, None),
    'safe_guard_step7': (V4, None),
    'guard_code_rebase_while_pinned_fails': (V4, 'GcMarkerNeverFails'),
    'guard_code_rebase_while_pinned_reads': (V4, 'GcMarkerReadsCorrect'),
    'guard_clamp_rebase_reads': (V4, 'GcMarkerReadsCorrect'),
    'bad_guard_fallback_unguarded': (V4, 'GcMarkerReadsCorrect'),
    'bad_guard_relocate_early': (V4, 'GcMarkerReadsCorrect'),
    'bad_guard_stamp_before_relocate': (V4, 'GcMarkerReadsCorrect'),
    'witness_guard_fallback_read': (V4, 'NoFallbackRead'),
    'witness_guard_window_read': (V4, 'NoWindowRead'),
    'witness_guard_relocated_read': (V4, 'NoRelocatedRead'),
}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, (spec, invariant) in CASES.items():
        with tempfile.TemporaryDirectory(prefix='inplace-versions-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx16g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '8', '-metadir', tmp, '-config', case + '.cfg',
                   spec + '.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=1800)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', run.stdout)
        expected = (run.returncode == 0 and 'No error has been found' in run.stdout) if invariant is None else (
            run.returncode == 12 and f'Invariant {invariant} is violated' in run.stdout)
        results.append({'case': case, 'spec': spec, 'expected_invariant': invariant, 'exit_code': run.returncode,
                        'passed': expected, 'counts': dict(zip(['generated','distinct','queued'],
                         [int(v.replace(',', '')) for v in counts.groups()])) if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not expected:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE/(V1+'.tla'), HERE/(V2+'.tla'), HERE/(V3+'.tla'), HERE/(V4+'.tla'), HERE/'check.py', HERE/'README.md', *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java','-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
              text=True).stdout, 'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
    (evidence/'checks.json').write_text(json.dumps(report, indent=2)+'\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
