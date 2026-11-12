#!/usr/bin/env python3
"""Finite scoped-mutator obligations. Exact controls; no runtime execution.

Run all: python3 check.py
Run selected: python3 check.py case_name ...  (separate subset receipt)
TLA_JAR may select a local tla2tools.jar. Every check runs one TLC worker.
Safety checks require exhaustive exit 0 with zero queued states; negative and
reachability controls require exit 12 and the named invariant/property. Sources,
configs, runner, raw logs, jar and Java version are bound into each receipt.
The models are separate obligations, not a product/refinement/full-GC proof.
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


def segment(name, fault='None', segments=2, snapshot=False, boundary='poll',
            pin=False, roots=True, other=False, intent=False, expected=None):
    CASES[name] = dict(module='Segment', constants=dict(Fault=fault, Budget=2,
        MaxSegments=segments, SnapshotActive=snapshot, Boundary=boundary,
        EscapePin=pin, RootsSupported=roots, OtherActive=other,
        InitialIntent=intent), expected=expected,
        invariants=['ReadsProtected', 'ReadsMapped', 'ArgumentsFormedAfterPoll',
                    'BudgetBounded', 'RootsPublishedCompletely',
                    'NoSnapshotBypass', 'EscapingPinProtected', 'OtherMutatorProtected',
                    'IntentFreeAdmission', 'MoveHasRootAuthority'])


segment('segment_safe')
segment('segment_safe_mvcc_snapshot', snapshot=True)
segment('segment_safe_host', boundary='host')
segment('segment_safe_suspend', boundary='suspend')
segment('segment_safe_trap', boundary='trap')
segment('segment_safe_escaping_pin', pin=True)
segment('segment_safe_unsupported_roots', roots=False)
segment('segment_safe_other_mutator', other=True)
segment('segment_safe_source_intent', intent=True)
segment('segment_safe_empty_handoff', roots=False)
segment('segment_bad_early_drop', fault='EarlyDrop', expected='ReadsProtected')
segment('segment_bad_stale_capability', fault='KeepCapability', expected='ReadsProtected')
segment('segment_bad_wrong_raw_anchor', fault='IgnoreRawAnchor', expected='ReadsProtected')
segment('segment_bad_pre_poll_argument', fault='ArgumentBeforePoll', expected='ArgumentsFormedAfterPoll')
segment('segment_bad_cached_mapping', fault='CachedPointer', expected='ReadsMapped')
segment('segment_bad_no_byte_guard', fault='NoByteGuard', expected='ReadsMapped')
segment('segment_bad_budget', fault='IgnoreBudget', expected='BudgetBounded')
segment('segment_bad_root_omission', fault='OmitRoot', expected='RootsPublishedCompletely')
segment('segment_bad_snapshot_bypass', fault='BypassSnapshot', snapshot=True, expected='NoSnapshotBypass')
segment('segment_bad_escaping_pin', fault='IgnoreEscapingPin', pin=True, expected='EscapingPinProtected')
segment('segment_bad_other_mutator', fault='IgnoreOtherMutator', other=True, expected='OtherMutatorProtected')
segment('segment_bad_source_intent', fault='IgnoreSourceIntent', intent=True, expected='IntentFreeAdmission')
segment('segment_bad_empty_handoff_moves', fault='EmptyHandoffMoves', roots=False, expected='MoveHasRootAuthority')
segment('segment_witness_read', expected='NoReadWitness')
segment('segment_witness_capability_reuse', expected='NoReuseCapabilityWitness')
segment('segment_witness_resume_after_move', expected='NoResumeAfterMoveWitness')
segment('segment_witness_trace_while_active', expected='NoTraceWhileActiveWitness')
segment('segment_witness_host_handoff', boundary='host', expected='NoHandoffWitness')
segment('segment_witness_suspend_handoff', boundary='suspend', expected='NoHandoffWitness')
segment('segment_witness_trap_handoff', boundary='trap', expected='NoHandoffWitness')
segment('segment_witness_pinned_move', pin=True, expected='NoPinnedMoveWitness')
segment('segment_witness_wait_for_other', other=True, expected='NoWaitForOtherWitness')
segment('segment_witness_source_intent_rejection', intent=True, expected='NoIntentRejectWitness')
segment('segment_witness_empty_resume', roots=False, expected='NoEmptyResumeWitness')


def visibility(name, fault='None', mvcc=False, own=True, expected=None):
    CASES[name] = dict(module='Visibility', constants=dict(Fault=fault, MVCC=mvcc,
        OwnWrites=own), expected=expected,
        invariants=['ReadsSelectOracle', 'PermissionSampleValid', 'FreshSlowSamples', 'ContextBound'])


visibility('visibility_safe_single')
visibility('visibility_safe_mvcc', mvcc=True)
visibility('visibility_safe_single_no_local_write', own=False)
visibility('visibility_bad_stale_cc', fault='IgnoreCCVersion', expected='ReadsSelectOracle')
visibility('visibility_bad_own_write', fault='IgnoreWorkspace', mvcc=True, expected='ReadsSelectOracle')
visibility('visibility_bad_transaction', fault='IgnoreTransaction', expected='ContextBound')
visibility('visibility_bad_permission', fault='IgnorePermission', expected='PermissionSampleValid')
visibility('visibility_bad_cached_decision', fault='CachedDecision', expected='FreshSlowSamples')
visibility('visibility_bad_cached_forward', fault='CachedForward', expected='FreshSlowSamples')
visibility('visibility_witness_own_write', mvcc=True, expected='NoOwnWriteReadWitness')
visibility('visibility_witness_new_commit', expected='NoCommittedReadWitness')
visibility('visibility_witness_abort', expected='NoAbortReadWitness')
visibility('visibility_witness_two_reads', mvcc=True, expected='NoTwoReadsWitness')
visibility('visibility_witness_new_snapshot', mvcc=True, expected='NoNewSnapshotReadWitness')

CASES['poll_safe'] = dict(module='Poll', constants=dict(Fault='None', Budget=2),
    expected=None, invariants=['BudgetBounded'], properties=['EventuallyHandoff'])
CASES['poll_bad_no_poll'] = dict(module='Poll', constants=dict(Fault='NoPoll', Budget=2),
    expected='BudgetBounded', invariants=[])
CASES['poll_bad_no_handoff'] = dict(module='Poll', constants=dict(Fault='NoHandoff', Budget=2),
    expected='EventuallyHandoff', temporal=True, invariants=[])
CASES['poll_witness_handoff'] = dict(module='Poll', constants=dict(Fault='None', Budget=2),
    expected='NoHandoffWitness', invariants=[])


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_configs():
    for name, case in CASES.items():
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        for key, value in case['constants'].items():
            value = str(value).upper() if isinstance(value, bool) else json.dumps(value)
            text += f' {key} = {value}\n'
        text += 'CHECK_DEADLOCK FALSE\n'
        if case['expected']:
            kind = 'PROPERTY' if case.get('temporal') else 'INVARIANT'
            text += kind + ' ' + case['expected'] + '\n'
        else:
            text += 'INVARIANTS\n ' + '\n '.join(case['invariants']) + '\n'
            if case.get('properties'):
                text += 'PROPERTIES\n ' + '\n '.join(case['properties']) + '\n'
        (HERE / (name + '.cfg')).write_text(text)


def main():
    selected = sys.argv[1:] or list(CASES)
    if selected == ['--list']:
        print('\n'.join(CASES))
        return 0
    if any(n not in CASES for n in selected):
        raise SystemExit('Unknown case')
    write_configs()
    sources = [Path(__file__), *sorted(HERE.glob('*.tla')), *sorted(HERE.glob('*.cfg'))]
    before = {p.name: sha(p) for p in sources}
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for name in selected:
        case = CASES[name]
        with tempfile.TemporaryDirectory(prefix='mutator-view-tlc-') as states:
            command = ['java', '-XX:+UseParallelGC', '-Xmx2g', '-cp', str(JAR),
                'tlc2.TLC', '-workers', '1', '-metadir', states, '-config',
                name + '.cfg', case['module'] + '.tla']
            try:
                run = subprocess.run(command, cwd=HERE, text=True, stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT, timeout=120)
                output, code = run.stdout, run.returncode
            except subprocess.TimeoutExpired as error:
                output = error.stdout or b''
                if isinstance(output, bytes):
                    output = output.decode(errors='replace')
                output += '\nINCOMPLETE: timeout is never a pass.\n'
                code = -1
        log = evidence / (name + '.log')
        log.write_text(output)
        match = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', output)
        counts = dict(zip(['generated','distinct','queued'],
            [int(v.replace(',','')) for v in match.groups()])) if match else None
        expected = case['expected']
        if not expected:
            passed = code == 0 and 'No error has been found' in output and counts is not None and counts['queued'] == 0
        elif case.get('temporal'):
            passed = code == 13 and 'Temporal properties were violated' in output
        else:
            passed = code == 12 and f'Invariant {expected} is violated' in output
        result = dict(case=name, module=case['module'], expected=expected,
            passed=passed, exit_code=code, counts=counts, command=command,
            log_sha256=sha(log))
        results.append(result)
        print(json.dumps(result), flush=True)
        if not passed:
            print(output[-4500:], flush=True)
    after = {p.name: sha(p) for p in sources}
    report = dict(passed=before == after and all(r['passed'] for r in results),
        sources_unchanged=before == after, source_sha256=after,
        base_commit='104234e8f31634fb77f21b2c3ad43b0d33e0115d',
        jar=str(JAR), jar_sha256=sha(JAR), results=results,
        java=subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT).stdout)
    dest = 'subset-checks.json' if sys.argv[1:] else 'checks.json'
    (evidence / dest).write_text(json.dumps(report, indent=2) + '\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
