#!/usr/bin/env python3
"""Bounded redesign gate only. Never invokes Cargo or changes production.

Every invocation preserves fresh logs and a complete source/config snapshot.
Safe cases must exhaust. Controls and reachability witnesses must fail exactly
the named invariant with TLC exit 12. No performance or liveness claim is made.
"""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = '3b0d1d7de9ccc711120a157bd87d099d018a5bc7'
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar')))
SAFETY = {
    'Lifetime': ['TypeOK', 'ReadMemorySafe', 'StableActiveMapping',
                 'FutureReferenceResolves', 'IdentityCorrect'],
    'Publication': ['TypeOK', 'ReadMemorySafe', 'CommittedBodyOnly',
                    'AcceptedValueCorrect', 'FixedSnapshotCorrect', 'CommittedRouteCoverage'],
}
CASES = {}


def add(name, module, constants, expected=None):
    kind = 'safe' if expected is None else 'witness' if expected.endswith('Witness') else 'negative'
    invariants = SAFETY[module] + [expected] if kind == 'witness' else [expected] if expected else SAFETY[module]
    CASES[name] = dict(module=module, constants=constants, kind=kind,
                       expected=expected, invariants=invariants)


def life(name, fault='None', trace=True, domain='root', expected=None):
    add('life_' + name, 'Lifetime', dict(Fault=fault, Trace=trace, TargetDomain=domain), expected)


life('safe_retained_E')
life('safe_without_E', trace=False)
for domain in ['root', 'heap', 'host', 'workspace', 'stack', 'E']:
    life('bad_skipped_' + domain, fault='Skip_' + domain, expected='FutureReferenceResolves')
life('bad_epochs_only', fault='EpochOnly', expected='FutureReferenceResolves')
life('bad_generation_ABA', fault='WrapABA', expected='IdentityCorrect')
life('bad_no_epoch_drain', fault='IgnoreEpoch', expected='ReadMemorySafe')
life('bad_writer_base', fault='WriterBase', expected='StableActiveMapping')
life('bad_escaped_pointer', fault='KeepPointer', expected='FutureReferenceResolves')
life('bad_retire_before_durable_seal', fault='RetireBeforeSeal', expected='FutureReferenceResolves')
life('bad_recovery_old_root', fault='RecoveryOldRoot', expected='FutureReferenceResolves')
for domain in ['root', 'heap', 'host', 'workspace', 'stack', 'E']:
    life('witness_future_' + domain, domain=domain, expected='NoDomainWitness')
life('witness_recovery_after_reuse', expected='NoRecoveryWitness')
life('witness_two_readers', expected='NoTwoReadersWitness')
life('witness_handoff_then_future_read', expected='NoBoundaryWitness')


def pub(name, fault='None', visibility='single', trace=False, memo=True,
        outcome='committed', expected=None):
    add('pub_' + name, 'Publication', dict(Fault=fault, Visibility=visibility,
        Trace=trace, Memo=memo, Outcome=outcome), expected)


pub('safe_single')
pub('safe_mvcc_E', visibility='mvcc', trace=True)
pub('safe_without_memo', memo=False)
pub('safe_aborted_publication', outcome='aborted')
pub('bad_early_link', fault='EarlyLink', expected='ReadMemorySafe')
pub('bad_unmapped_target_header', fault='SkipBounds', expected='ReadMemorySafe')
pub('bad_no_terminal_observation', fault='IgnoreDecision', expected='CommittedBodyOnly')
pub('bad_incomplete_commit_routes', fault='CommitBeforeLinks', expected='CommittedRouteCoverage')
pub('bad_no_post_validation', fault='NoPost', expected='AcceptedValueCorrect')
pub('bad_wrong_expected_version', fault='WrongExpected', expected='AcceptedValueCorrect')
pub('bad_memo_across_snapshot', fault='KeepMemo', visibility='mvcc', expected='FixedSnapshotCorrect')
pub('bad_memo_across_epoch', fault='KeepSegmentMemo', expected='ReadMemorySafe')
pub('bad_snapshot_not_retained', fault='IgnoreSnapshot', visibility='mvcc', expected='ReadMemorySafe')
pub('bad_E_not_retained', fault='IgnoreE', trace=True, expected='ReadMemorySafe')
pub('bad_recovery_trust_cell', fault='TrustCells', expected='ReadMemorySafe')
pub('witness_direct_decision', expected='NoDirectWitness')
pub('witness_prefix_refresh', expected='NoRefreshWitness')
pub('witness_warm_memo', expected='NoMemoWitness')
pub('witness_canonical_recert', expected='NoRecertWitness')
pub('witness_exact_version_fallback', expected='NoFallbackWitness')
pub('witness_recovery', expected='NoRecoveryWitness')
pub('witness_retained_E', trace=True, visibility='mvcc', expected='NoTraceWitness')
pub('witness_old_snapshot_after_commit', visibility='mvcc', expected='NoHistoricalWitness')
pub('witness_reclaim', expected='NoReclaimWitness')


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def production_inventory():
    names = subprocess.check_output(['git', 'ls-files', '--', 'crates', 'src',
        'Cargo.toml', 'Cargo.lock', 'build.rs'], cwd=REPO, text=True).splitlines()
    return {name: sha(REPO / name) for name in sorted(set(names)) if (REPO / name).is_file()}


def configs():
    for name, case in CASES.items():
        lines = ['SPECIFICATION Spec', 'CONSTANTS']
        for key, value in case['constants'].items():
            rendered = ('TRUE' if value else 'FALSE') if isinstance(value, bool) else json.dumps(value)
            lines.append(' ' + key + ' = ' + rendered)
        lines += ['CHECK_DEADLOCK FALSE', 'INVARIANTS', *[' ' + i for i in case['invariants']]]
        (HERE / (name + '.cfg')).write_text('\n'.join(lines) + '\n')


def parse(raw, code, case):
    text = raw.decode(errors='replace')
    matches = re.findall(r'^([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue\.$', text, re.M)
    counts = dict(zip(['generated', 'distinct', 'queued'],
        [int(v.replace(',', '')) for v in matches[0]])) if len(matches) == 1 else None
    errors = re.findall(r'^Error: (.+)$', text, re.M)
    finished = bool(re.search(r'^Finished in .+$', text, re.M))
    if case['kind'] == 'safe':
        passed = (code == 0 and not errors and counts is not None and counts['queued'] == 0
            and finished and text.count('Model checking completed. No error has been found.') == 1)
    else:
        passed = (code == 12 and counts is not None and finished
            and errors == ['Invariant ' + case['expected'] + ' is violated.',
                           'The behavior up to this point is:']
            and bool(re.search(r'^State 1: <Initial predicate>', text, re.M)))
    return bool(passed), counts, errors


def main():
    names = sys.argv[1:] or list(CASES)
    if names == ['--list']:
        print('\n'.join(CASES)); return 0
    if len(set(names)) != len(names) or any(n not in CASES for n in names):
        raise SystemExit('Unknown or duplicate case')
    configs()
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    index = 1
    while (evidence / ('run-%03d' % index)).exists():
        index += 1
    run_dir = evidence / ('run-%03d' % index)
    run_dir.mkdir()
    inputs = run_dir / 'inputs'; inputs.mkdir()
    files = [HERE / 'check.py', *sorted(HERE.glob('*.tla')), *sorted(HERE.glob('*.cfg'))]
    sources = {f.name: sha(f) for f in files}
    for f in files:
        shutil.copyfile(f, inputs / f.name)
    production = production_inventory()
    head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=REPO, text=True).strip()
    jar = sha(JAR)
    java = subprocess.check_output(['java', '-version'], stderr=subprocess.STDOUT, text=True)

    def run(name):
        case = CASES[name]
        with tempfile.TemporaryDirectory(prefix='states-', dir=run_dir) as states:
            command = ['java', '-XX:+UseParallelGC', '-Xmx768m', '-cp', str(JAR),
                'tlc2.TLC', '-workers', '1', '-metadir', states,
                '-config', name + '.cfg', case['module'] + '.tla']
            started = time.monotonic()
            try:
                done = subprocess.run(command, cwd=HERE, stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT, timeout=60)
                raw, code = done.stdout, done.returncode
            except subprocess.TimeoutExpired as exc:
                raw, code = (exc.stdout or b'') + b'\nINCOMPLETE timeout\n', -1
        log = run_dir / (name + '.log'); log.write_bytes(raw)
        passed, counts, errors = parse(raw, code, case)
        result = dict(case=name, **case, passed=passed, exit_code=code, counts=counts,
            errors=errors, command=command, seconds=time.monotonic() - started,
            log=log.name, log_sha256=sha(log))
        print(json.dumps({k: result[k] for k in ['case', 'passed', 'exit_code', 'counts']}), flush=True)
        if not passed:
            print(raw.decode(errors='replace')[-2200:], flush=True)
        return result

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(run, names))
    stable = sources == {f.name: sha(f) for f in files}
    production_stable = production == production_inventory()
    jar_stable = jar == sha(JAR)
    receipt = dict(base_commit=BASE, observed_commit=head, full_run=not sys.argv[1:],
        passed=stable and production_stable and jar_stable and head == BASE
            and all(row['passed'] for row in results),
        source_sha256=sources, sources_unchanged=stable,
        production_sha256=production, production_inputs_unchanged=production_stable,
        jar=str(JAR), jar_sha256=jar, jar_unchanged=jar_stable, java=java,
        selected=names, by_kind=dict(Counter(row['kind'] for row in results)), results=results)
    target = run_dir / 'checks.json'
    target.write_text(json.dumps(receipt, indent=2) + '\n')
    print(json.dumps(dict(receipt=str(target.relative_to(HERE)), passed=receipt['passed'],
                         cases=len(results), by_kind=receipt['by_kind'])), flush=True)
    return 0 if receipt['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
