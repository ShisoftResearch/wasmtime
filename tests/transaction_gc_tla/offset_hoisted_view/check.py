#!/usr/bin/env python3
"""Fresh finite hoisted-view gate, no Cargo/native/production writes.

Full: python3 check.py; subset: python3 check.py NAME ...; list: --list.
Safe cases exhaust without constraints or symmetry. Reachability deliberately
violates a No...Witness invariant while also checking all safety invariants.
Fault controls isolate one named safety invariant. Exact exit/log contracts,
source/config/runner hashes, jar, Java, inspected production inputs and raw logs
are recorded. A subset never overwrites the full receipt. No proof of Rust,
weak memory, arbitrary integers, composed GC, or implementation refinement.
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
ROOT = HERE.parents[2]
BASE = '26223e7c3b3b9ab42319fefc8b5cc85b737d188f'
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar'))).resolve()
CASES = {}
SAFETY = {
    'Extent': ['ColdPinAuthenticated', 'WholeExtentCertified', 'ColdShapeCertified', 'ReadBounds',
        'ReadBlocks', 'ReadImmutableMapping', 'RequestAndDecoderSafe', 'NoMappedEscape'],
    'Owner': ['ReadProtected', 'ReadContextBound', 'LiveAdmissionSampled',
        'NoChildWithMappedBorrow', 'ErrorClearsOwner'],
    'Semantics': ['AcceptedSemantics', 'PreProtocol', 'EpochNoABA'],
}
PRODUCTION = [
    'crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/borrowed.rs',
    'crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/collective.rs',
    'crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read.rs',
    'crates/wasmtime/src/runtime/transaction/state/direct_chain_read.rs',
    'crates/wasmtime/src/runtime/transaction/state/direct_mutator.rs',
    'crates/wasmtime/src/runtime/transaction/region_runtime/atomic_read_witness.rs',
    'crates/wasmtime/src/runtime/transaction/object_heap.rs',
    'crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/immutable_read.rs',
]


def add(name, module, constants, expected=None):
    kind = 'safe' if expected is None else 'witness' if expected.startswith('No') and expected.endswith('Witness') else 'negative'
    invariants = SAFETY[module] + [expected] if kind == 'witness' else [expected] if expected else SAFETY[module]
    CASES[name] = dict(module=module, constants=constants, expected=expected,
                       kind=kind, invariants=invariants)


def extent(name, fault='None', layout='valid', shape='struct', mode='hoisted', expected=None):
    add('extent_' + name, 'Extent', dict(Fault=fault, Layout=layout, Shape=shape, Mode=mode), expected)


extent('safe_struct')
extent('safe_array', shape='array')
extent('safe_dynamic_comparator', mode='dynamic')
for layout in ['allocation', 'tail', 'pin', 'source', 'offset', 'unproven', 'unsupported', 'pending', 'control', 'malformedBlock', 'shape', 'divisibility', 'badValue']:
    extent('safe_' + layout, layout=layout, shape='array')
for name, fault, layout, invariant in [
    ('unproven_fullrange', 'SkipFullScan', 'valid', 'WholeExtentCertified'),
    ('malformed_uncached_block', 'SkipFullScan', 'malformedBlock', 'ReadBlocks'),
    ('allocation', 'SkipExtent', 'allocation', 'ReadBounds'),
    ('tail', 'SkipExtent', 'tail', 'ReadBounds'),
    ('pin', 'SkipPin', 'pin', 'ColdPinAuthenticated'),
    ('offset', 'SkipPin', 'offset', 'ReadImmutableMapping'),
    ('source', 'SkipPin', 'source', 'ReadImmutableMapping'),
    ('pending', 'SkipImmutable', 'pending', 'ReadImmutableMapping'),
    ('control', 'SkipImmutable', 'control', 'ReadImmutableMapping'),
    ('shape', 'SkipShape', 'shape', 'ColdShapeCertified'),
    ('divisibility', 'SkipShape', 'divisibility', 'ColdShapeCertified'),
    ('payload_write', 'MutatePayload', 'valid', 'ReadImmutableMapping'),
    ('unmap', 'UnmapPin', 'valid', 'ReadImmutableMapping'),
    ('request', 'SkipRequest', 'valid', 'RequestAndDecoderSafe'),
    ('decoder', 'SkipDecoder', 'badValue', 'RequestAndDecoderSafe'),
    ('escape', 'EscapePointer', 'valid', 'NoMappedEscape'),
]:
    extent('bad_' + name, fault=fault, layout=layout, expected=invariant)
for name, invariant, layout, shape in [
    ('warm', 'NoWarmWitness', 'valid', 'struct'),
    ('evicted_proofs', 'NoEvictedWarmWitness', 'valid', 'struct'),
    ('remapped', 'NoRemappedWarmWitness', 'valid', 'struct'),
    ('array_length', 'NoLengthWitness', 'valid', 'array'),
    ('malformed_fallback', 'NoFallbackWitness', 'malformedBlock', 'struct'),
    ('unproven_fallback', 'NoFallbackWitness', 'unproven', 'struct'),
    ('decoder_reject', 'NoBadValueWitness', 'badValue', 'struct'),
]:
    extent('witness_' + name, layout=layout, shape=shape, expected=invariant)


def owner(name, fault='None', boundary='poll', foreign='none', exit='ok', gate='recovery', expected=None):
    add('owner_' + name, 'Owner', dict(Fault=fault, Boundary=boundary, Foreign=foreign, Exit=exit, Gate=gate), expected)


for boundary in ['host', 'poll', 'workspace', 'snapshot', 'transaction', 'terminal', 'abort', 'source']:
    owner('safe_' + boundary, boundary=boundary)
    owner('bad_retain_' + boundary, boundary=boundary, fault='KeepCapability', expected='ReadContextBound')
for field in ['tx', 'snapshot', 'workspace', 'nonce', 'source', 'anchor', 'guard', 'incarnation']:
    owner('safe_foreign_' + field, foreign=field)
    owner('bad_adopt_' + field, foreign=field, fault='SkipAdoption', expected='ReadContextBound')
for outcome in ['error', 'trap', 'panic']:
    owner('safe_' + outcome, exit=outcome)
    owner('bad_cleanup_' + outcome, exit=outcome, fault='NoCleanup', expected='ErrorClearsOwner')
owner('bad_reclaim_old_view', fault='KeepCapability', expected='ReadProtected')
owner('bad_nonce_ABA', fault='NonceABA', expected='ReadContextBound')
owner('bad_reenter', fault='ReenterState', expected='ReadProtected')
owner('bad_child_borrow', fault='ChildWhileBorrowed', expected='NoChildWithMappedBorrow')
owner('bad_cached_admission', fault='CacheAdmission', expected='LiveAdmissionSampled')
owner('bad_poison', fault='Poison', gate='poison', expected='LiveAdmissionSampled')
for gate in ['recovery', 'pending', 'retained', 'quarantine', 'poison']:
    owner('safe_admission_' + gate, gate=gate)
owner('witness_warm', expected='NoWarmWitness')
owner('witness_reuse', expected='NoReuseWitness')
owner('witness_move_reclaim_resume', expected='NoReclaimedResumeWitness')
owner('witness_admission_reject', expected='NoRejectWitness')
owner('witness_inflight_finish', expected='NoInflightFinishWitness')
owner('witness_cleanup', exit='panic', expected='NoCleanupWitness')


def semantics(name, fault='None', mvcc=False, change='commit', expected=None):
    add('semantic_' + name, 'Semantics', dict(Fault=fault, MVCC=mvcc, Change=change), expected)


for mvcc in [False, True]:
    for change in ['commit', 'revoke', 'unrelated']:
        semantics('safe_' + ('mvcc_' if mvcc else 'single_') + change, mvcc=mvcc, change=change)
semantics('bad_post', fault='SkipPost', expected='AcceptedSemantics')
semantics('bad_pre_protocol', fault='SkipPre', expected='PreProtocol')
semantics('bad_late_witness', fault='LateWitness', expected='AcceptedSemantics')
semantics('bad_no_odd', fault='NoOdd', expected='AcceptedSemantics')
semantics('bad_epoch_wrap', fault='WrapEpoch', expected='AcceptedSemantics')
semantics('bad_mvcc_permission', fault='SkipMVCC', mvcc=True, change='revoke', expected='AcceptedSemantics')
semantics('bad_backdated_publication', fault='Backdate', mvcc=True, expected='AcceptedSemantics')
semantics('witness_warm', expected='NoAcceptedWitness')
semantics('witness_twice', expected='NoTwiceWitness')
semantics('witness_stamp_reject', expected='NoRejectWitness')
semantics('witness_mvcc_future_commit', mvcc=True, expected='NoMVCCCommitWitness')
semantics('witness_refresh', change='unrelated', expected='NoRefreshWitness')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def configs():
    for name, c in CASES.items():
        lines = ['SPECIFICATION Spec', 'CONSTANTS']
        for k, v in c['constants'].items():
            lines.append(' ' + k + ' = ' + (str(v).upper() if isinstance(v, bool) else json.dumps(v)))
        lines += ['CHECK_DEADLOCK FALSE', 'INVARIANTS', *[' ' + i for i in c['invariants']]]
        (HERE / (name + '.cfg')).write_text('\n'.join(lines) + '\n')


def contract(output, code, c):
    counts_matches = re.findall(r'^([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue\.$', output, re.M)
    counts = dict(zip(['generated', 'distinct', 'queued'], [int(v.replace(',', '')) for v in counts_matches[0]])) if len(counts_matches) == 1 else None
    errors = re.findall(r'^Error: (.+)$', output, re.M)
    finished = bool(re.search(r'^Finished in .+$', output, re.M))
    if c['kind'] == 'safe':
        ok = (code == 0 and not errors and finished and counts is not None and counts['queued'] == 0
              and output.count('Model checking completed. No error has been found.') == 1)
    else:
        ok = (code == 12 and finished and counts is not None
              and errors == [f"Invariant {c['expected']} is violated.", 'The behavior up to this point is:']
              and bool(re.search(r'^State 1: <Initial predicate>', output, re.M)))
    return bool(ok), counts, errors


def main():
    selected = sys.argv[1:] or list(CASES)
    if selected == ['--list']:
        print('\n'.join(CASES)); return 0
    if len(set(selected)) != len(selected) or any(n not in CASES for n in selected):
        raise SystemExit('Unknown or duplicate case')
    configs()
    sources = [Path(__file__), *sorted(HERE.glob('*.tla')), *sorted(HERE.glob('*.cfg'))]
    before = {p.name: sha(p) for p in sources}
    prod_before = {p: sha(ROOT / p) for p in PRODUCTION}
    head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
    jar_before = sha(JAR)
    java = subprocess.run(['java', '-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=True).stdout.decode()
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for name in selected:
        c = CASES[name]
        with tempfile.TemporaryDirectory(prefix='hoisted-view-tlc-') as states:
            command = ['java', '-XX:+UseParallelGC', '-Xmx1g', '-cp', str(JAR), 'tlc2.TLC',
                       '-workers', '1', '-metadir', states, '-config', name + '.cfg', c['module'] + '.tla']
            try:
                run = subprocess.run(command, cwd=HERE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
                raw, code = run.stdout, run.returncode
            except subprocess.TimeoutExpired as error:
                raw, code = (error.stdout or b'') + b'\nINCOMPLETE: timeout is never a pass.\n', -1
        log = evidence / (name + '.log')
        log.write_bytes(raw)
        passed, counts, errors = contract(raw.decode(errors='replace'), code, c)
        r = dict(case=name, **c, passed=passed, exit_code=code, counts=counts, errors=errors,
                 command=command, log=log.name, log_sha256=sha(log))
        results.append(r)
        print(json.dumps(dict(case=name, passed=passed, exit=code, counts=counts)), flush=True)
        if not passed:
            print(raw.decode(errors='replace')[-3500:], flush=True)
    after = {p.name: sha(p) for p in sources}
    prod_after = {p: sha(ROOT / p) for p in PRODUCTION}
    jar_after = sha(JAR)
    report = dict(passed=before == after and prod_before == prod_after and jar_before == jar_after
        and head == BASE and all(r['passed'] for r in results),
        full_run=not sys.argv[1:], base_commit=BASE, observed_commit=head,
        sources_unchanged=before == after, source_sha256=before,
        production_inputs_unchanged=prod_before == prod_after, production_sha256=prod_before,
        jar=str(JAR), jar_sha256=jar_before, jar_unchanged=jar_before == jar_after,
        java=java, selected=selected, results=results)
    destination = 'checks.json' if report['full_run'] else 'subset-checks.json'
    (evidence / destination).write_text(json.dumps(report, indent=2) + '\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
