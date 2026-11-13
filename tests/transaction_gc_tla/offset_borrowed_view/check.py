#!/usr/bin/env python3
"""Focused borrowed-view checks; no runtime, Cargo or benchmark execution.

Every complete run freezes source/config/runner hashes and binds exact TLC logs,
jar and Java version. Safe checks must exhaust with zero queued states. Negative
controls and reachability witnesses require exit 12 and the configured invariant.
Partial named runs write a separate subset receipt. No state-space constraints,
symmetry, fairness assumptions or truncation are used. These are separate finite
obligations, not a composed GC/CC/durability or Rust memory-model proof.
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
JAR = Path(os.environ.get('TLA_JAR', '/home/shisoft/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar'))
CASES = {}


def case(name, module, constants, invariants, expected=None):
    CASES[name] = dict(module=module, constants=constants,
                       invariants=invariants, expected=expected)


def borrowed(name, fault='None', exit='ok', expected=None):
    case(name, 'Borrowed', dict(Fault=fault, Exit=exit),
         ['ReadsBorrowed','ExclusiveBorrow','NoMappedEscape','RestoredFresh'], expected)


borrowed('borrow_safe')
borrowed('borrow_safe_error', exit='error')
borrowed('borrow_safe_trap', exit='trap')
borrowed('borrow_safe_panic', exit='panic')
borrowed('borrow_bad_stale_view', fault='StaleBorrow', expected='ReadsBorrowed')
borrowed('borrow_bad_yield_live_view', fault='YieldWhileBorrowed', expected='ReadsBorrowed')
borrowed('borrow_bad_restore_stale', fault='RestoreStale', expected='RestoredFresh')
borrowed('borrow_bad_restore_error', fault='RestoreError', exit='error', expected='RestoredFresh')
borrowed('borrow_bad_escape', fault='ReturnMappedPointer', expected='NoMappedEscape')
borrowed('borrow_bad_reentry', fault='ReenterDecoder', expected='ExclusiveBorrow')
borrowed('borrow_bad_drop_guard', fault='DropGuard', expected='ReadsBorrowed')
borrowed('borrow_witness_read', expected='NoReadWitness')
borrowed('borrow_witness_restore', expected='NoRestoreWitness')
borrowed('borrow_witness_discard', exit='error', expected='NoDiscardWitness')


def admission(name, fault='None', gate='recovery', expected=None):
    case(name, 'Admission', dict(Fault=fault, Gate=gate),
         ['AcceptedUnderOpenGate','NoRepairUnderOldGuard'], expected)


for gate in ['recovery','pending','retained']:
    admission('admission_safe_'+gate, gate=gate)
    admission('admission_bad_late_'+gate, fault='LateClose', gate=gate,
              expected='AcceptedUnderOpenGate')
admission('admission_bad_cached_open', fault='CacheOpen', expected='AcceptedUnderOpenGate')
admission('admission_bad_poison', fault='IgnorePoison', expected='AcceptedUnderOpenGate')
admission('admission_bad_live_repair', fault='RepairWithGuard', expected='NoRepairUnderOldGuard')
admission('admission_witness_accept', expected='NoAcceptWitness')
admission('admission_witness_reject', expected='NoRejectWitness')
admission('admission_witness_inflight_finish', expected='NoInflightFinishWitness')
admission('admission_witness_reopen', expected='NoReopenWitness')


def pin(name, fault='None', kind='payload', end=12, certified=12,
        committed=True, expected=None):
    case(name, 'PinnedPayload', dict(Fault=fault, Kind=kind, End=end,
         CertifiedEnd=certified, InitiallyCommitted=committed),
         ['ReadLifetime','ReadMapping','ReadImmutable','ReadBounds',
          'BytewiseAlignment','NoPointerEscape'], expected)


pin('pin_safe')
pin('pin_safe_extension', end=20, certified=24)
pin('pin_safe_pending', committed=False)
pin('pin_safe_reject_control', kind='forward')
pin('pin_safe_object_bounds', end=20)
pin('pin_bad_unmap_pinned', fault='UnmapPinned', expected='ReadMapping')
pin('pin_bad_writer_pointer', fault='UseWriterMap', expected='ReadMapping')
pin('pin_bad_no_user', fault='PinWithoutUser', expected='ReadLifetime')
pin('pin_bad_mutable_control', fault='ExposeMutable', kind='forward', expected='ReadImmutable')
pin('pin_bad_pending_payload', fault='ExposeMutable', committed=False, expected='ReadImmutable')
pin('pin_bad_payload_write', fault='WritePayload', expected='ReadImmutable')
pin('pin_bad_aligned_reference', fault='AlignedU64Reference', expected='BytewiseAlignment')
pin('pin_bad_escape', fault='EscapePointer', expected='NoPointerEscape')
pin('pin_witness_read', expected='NoReadWitness')
pin('pin_witness_remap', expected='NoRemapReadWitness')
pin('pin_witness_cache_replacement', expected='NoCacheReplaceReadWitness')
pin('pin_witness_extension', end=20, certified=24, expected='NoReadWitness')
pin('pin_witness_control_reject', kind='forward', expected='NoRejectWitness')


def authority(name, fault='None', mvcc=False, expected=None):
    case(name, 'Authority', dict(Fault=fault, MVCC=mvcc),
         ['ReadsMatchPolicy','ZeroSticky'], expected)


authority('authority_safe_single')
authority('authority_safe_mvcc', mvcc=True)
authority('authority_bad_late_witness', fault='LateWitness', expected='ReadsMatchPolicy')
authority('authority_bad_no_odd', fault='NoOdd', expected='ReadsMatchPolicy')
authority('authority_bad_wrap', fault='WrapEpoch', expected='ReadsMatchPolicy')
authority('authority_bad_pending_release', fault='ReleasePending', expected='ReadsMatchPolicy')
authority('authority_bad_backdated_commit', fault='BackdatedCommit', mvcc=True,
          expected='ReadsMatchPolicy')
authority('authority_witness_hot_read', expected='NoAcceptedWitness')
authority('authority_witness_factory', expected='NoFactoryWitness')
authority('authority_witness_unrelated_reject', expected='NoUnrelatedRejectWitness')
authority('authority_witness_sticky_zero', expected='NoOverflowWitness')
authority('authority_witness_snapshot_pending', mvcc=True,
          expected='NoSnapshotPendingWitness')



def chain(name, fault='None', snapshot=1, mode='reader', expected=None):
    case(name, 'AtomicChain', dict(Fault=fault, Snapshot=snapshot, Mode=mode),
         ['PublishedInitialized','ForwardCurrentDescendant','ImmutableBackward',
          'AcquireSeesPublication','ShortcutMonotone','OldSnapshotPreserved',
          'SelectedEligible','CertificatesCanonical','FullRankClosure',
          'NoUseOfQuarantine'], expected)


chain('chain_safe_publication', mode='publication')
chain('chain_safe_combined_old', mode='combined')
chain('chain_safe_combined_latest', mode='combined', snapshot=99)
chain('chain_bad_ignore_quarantine', fault='IgnoreQuarantine', mode='publication', expected='NoUseOfQuarantine')
chain('chain_witness_quarantine', mode='publication', expected='NoQuarantineWitness')
chain('chain_witness_prepared_failure', mode='publication', expected='NoPreparedFailureWitness')
chain('chain_witness_unpublished_certificate', mode='publication', expected='NoUnpublishedCertificateWitness')
chain('chain_safe_old_snapshot')
chain('chain_safe_latest', snapshot=99)
chain('chain_safe_shortening', mode='shortening')
chain('chain_bad_uninitialized', fault='PublishUninitialized', mode='publication', expected='PublishedInitialized')
chain('chain_bad_no_release', fault='NoRelease', expected='AcquireSeesPublication')
chain('chain_bad_relaxed_load', fault='RelaxedAcquire', expected='AcquireSeesPublication')
chain('chain_bad_drop_backward', fault='DropBackward', mode='publication', expected='ImmutableBackward')
chain('chain_bad_same_id_fork', fault='SameIdFork', mode='shortening', expected='ForwardCurrentDescendant')
chain('chain_bad_null_shortcut', fault='ShortenNull', mode='shortening', expected='ForwardCurrentDescendant')
chain('chain_bad_shortcut_store', fault='ShortcutStore', mode='shortening', expected='ShortcutMonotone')
chain('chain_witness_two_appends', mode='publication', expected='NoAppendWitness')
chain('chain_witness_retry', mode='publication', expected='NoRetryWitness')
chain('chain_witness_acquire', expected='NoAcquireWitness')
chain('chain_witness_abort', mode='publication', expected='NoAbortWitness')
chain('chain_witness_cas_race', mode='shortening', expected='NoShortenRaceWitness')
chain('chain_witness_old_snapshot', expected='NoSnapshotWitness')


def access(name, fault='None', base=4, format=2, writable=True, expected=None):
    case(name, 'AtomicAccess', dict(Fault=fault, AuxBase=base, Format=format, Writable=writable),
         ['AtomicLayout','AtomicStorageWritable','NoMixedReadWrite',
          'AtomicLifetime','HostPinProtected'], expected)


access('access_safe_four_aligned')
access('access_safe_eight_aligned', base=0)
access('access_safe_old_format_reject', format=1)
access('access_safe_readonly_reject', writable=False)
access('access_bad_misaligned', fault='MisalignedCell', expected='AtomicLayout')
access('access_bad_old_size', fault='OldTailSize', expected='AtomicLayout')
access('access_bad_old_magic', fault='IgnoreFormat', format=1, expected='AtomicLayout')
access('access_bad_readonly_atomic', fault='ReadonlyAtomic', writable=False, expected='AtomicStorageWritable')
access('access_bad_mixed_reader', fault='MixedReader', expected='NoMixedReadWrite')
access('access_bad_mixed_writer', fault='MixedWrite', expected='NoMixedReadWrite')
access('access_bad_early_unprotect', fault='EarlyUnprotect', expected='AtomicLifetime')
access('access_bad_ignore_host_pin', fault='IgnoreHostPin', expected='HostPinProtected')
access('access_bad_reused_generation', fault='StalePinAuthority', expected='AtomicLifetime')
access('access_bad_writer_alias', fault='WriterAlias', expected='AtomicLifetime')
access('access_witness_atomic', expected='NoAtomicWitness')
access('access_witness_concurrent_cas', expected='NoConcurrentCASWitness')
access('access_witness_read_read', expected='NoReadReadWitness')
access('access_witness_reject_old', format=1, expected='NoRejectWitness')
access('access_witness_remap', expected='NoRemapAtomicWitness')


def recovery(name, fault='None', expected=None):
    case(name, 'AtomicRecovery', dict(Fault=fault),
         ['LPDependencies','DecisionsHaveLP','AdmissionAfterRepair',
          'RecoveredCellsCanonical','OldSnapshotBodyRetained'], expected)


recovery('recovery_safe')
recovery('recovery_bad_trust_cells', fault='TrustCells', expected='RecoveredCellsCanonical')
recovery('recovery_bad_early_open', fault='EarlyOpen', expected='AdmissionAfterRepair')
recovery('recovery_bad_dependencies', fault='SkipDependencies', expected='LPDependencies')
recovery('recovery_bad_commit_before_lp', fault='CommitBeforeLP', expected='DecisionsHaveLP')
recovery('recovery_witness_rebuild', expected='NoRecoveryWitness')
recovery('recovery_witness_pending_abort', expected='NoPendingRecoveryWitness')
recovery('recovery_witness_open', expected='NoOpenWitness')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    selected = sys.argv[1:] or list(CASES)
    if selected == ['--list']:
        print('\n'.join(CASES)); return 0
    if any(n not in CASES for n in selected):
        raise SystemExit('Unknown case')
    for name, c in CASES.items():
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        for k,v in c['constants'].items():
            text += ' '+k+' = '+(str(v).upper() if isinstance(v,bool) else json.dumps(v))+'\n'
        text += 'CHECK_DEADLOCK FALSE\nINVARIANTS\n '
        text += (c['expected'] or '\n '.join(c['invariants']))+'\n'
        (HERE/(name+'.cfg')).write_text(text)
    sources=[Path(__file__),*sorted(HERE.glob('*.tla')),*sorted(HERE.glob('*.cfg'))]
    before={p.name:sha(p) for p in sources}
    out=HERE/'evidence';out.mkdir(exist_ok=True);results=[]
    for name in selected:
        c=CASES[name]
        with tempfile.TemporaryDirectory(prefix='borrowed-view-tlc-') as states:
            command=['java','-XX:+UseParallelGC','-Xmx2g','-cp',str(JAR),'tlc2.TLC',
                     '-workers','1','-metadir',states,'-config',name+'.cfg',c['module']+'.tla']
            try:
                run=subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,timeout=120)
                text,code=run.stdout,run.returncode
            except subprocess.TimeoutExpired as e:
                text=e.stdout or b''
                if isinstance(text,bytes):text=text.decode(errors='replace')
                text+='\nINCOMPLETE: timeout is never a pass.\n';code=-1
        log=out/(name+'.log');log.write_text(text)
        m=re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',text)
        counts=dict(zip(['generated','distinct','queued'],[int(x.replace(',','')) for x in m.groups()])) if m else None
        expected=c['expected']
        passed=(code==0 and 'No error has been found' in text and counts is not None
                and counts['queued']==0) if expected is None else (
                code==12 and f'Invariant {expected} is violated' in text)
        result=dict(case=name,module=c['module'],expected=expected,passed=passed,
                    exit_code=code,counts=counts,command=command,log_sha256=sha(log))
        results.append(result);print(json.dumps(result),flush=True)
        if not passed:print(text[-4500:],flush=True)
    after={p.name:sha(p) for p in sources}
    report=dict(passed=before==after and all(r['passed'] for r in results),
        sources_unchanged=before==after,source_sha256=after,
        base_commit='f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a',
        jar=str(JAR),jar_sha256=sha(JAR),results=results,
        java=subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT).stdout)
    (out/('subset-checks.json' if sys.argv[1:] else 'checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if report['passed'] else 1


if __name__=='__main__':raise SystemExit(main())
