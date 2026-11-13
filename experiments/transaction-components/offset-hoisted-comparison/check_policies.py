#!/usr/bin/env python3
"""Check offset borrowed reads and dynamic witnesses across concurrency policies."""
import argparse
import gzip
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib

ROOT = Path(__file__).resolve().parents[3]
TRANSACTION = Path('crates/wasmtime/src/runtime/transaction')
USER_READ = TRANSACTION / 'persist/direct_address/user_read.rs'
COLLECTIVE = USER_READ.with_suffix('') / 'collective.rs'
BORROWED = USER_READ.with_suffix('') / 'borrowed.rs'
WITNESS = TRANSACTION / 'region_runtime/atomic_read_witness.rs'
BORROWED_FILTER = 'persist::direct_address::user_read::collective::borrowed::tests'
WITNESS_FILTER = 'region_runtime::atomic_read_witness::tests'
POLICIES = ('nowait-abort', 'optimistic-validation', 'strict-2pl',
            'timestamp-ordering', 'wait-die', 'wound-wait')
BORROWED_TESTS = {
    'repeated_warm_scalar_reads_retain_no_extra_references_or_record_scopes',
    'cold_adoption_checks_refuse_foreign_guard_nonce_source_and_context_before_reading',
    'whole_extent_certification_survives_record_block_proof_cache_eviction',
    'large_array_whole_extent_certification_keeps_every_block_warm_after_proof_eviction',
    'factory_rejects_bad_distant_array_block_generation_before_payload_exposure',
    'expired_guard_cannot_be_revived_by_a_pinned_mapping_or_facts',
    'warm_range_checks_and_abi_failures_preserve_exposure_counters',
    'warm_wrong_kind_and_exhausted_indices_never_expose_payload',
    'warm_pin_survives_independent_writer_mapping_growth',
    'factory_falls_back_for_unsupported_pins_and_rejects_delegated_foreign_ranges',
    'unselected_frame_cannot_mint_a_borrowed_view',
    'warm_array_length_and_element_projection_are_scope_free_and_bounded',
}
WITNESS_TESTS = {
    'witness_requires_completed_guard_and_invalidates_on_authority_access',
    'read_capture_checks_versions_terminal_decisions_and_release',
    'epoch_exhaustion_and_authority_poison_never_revalidate',
    'fast_admission_tracks_pending_gc_and_rejects_foreign_permits',
    'poisoned_gc_mutex_denies_fast_admission_even_with_open_mirror',
}


def load_shared():
    path = Path(__file__).with_name('run.py')
    spec = importlib.util.spec_from_file_location('offset_hoisted_comparison', path)
    shared = importlib.util.module_from_spec(spec)
    previous = sys.dont_write_bytecode
    try:
        sys.dont_write_bytecode = True
        spec.loader.exec_module(shared)
    finally:
        sys.dont_write_bytecode = previous
    return shared


def test_names(path, selector, shared):
    # These modules use ordinary #[test] functions, possibly with cfg
    # attributes. Fail closed if their layout changes beyond this recognizer.
    text = (ROOT / path).read_text()
    names = re.findall(r'#\[test\]\s*(?:#\[[^\n]*\]\s*)*fn\s+(\w+)\s*\(', text)
    shared.require(names and len(names) == len(set(names)) == text.count('#[test]'),
                   f'cannot inventory every test in {path}')
    return sorted('runtime::transaction::' + selector + '::' + name for name in names)


def expected_tests(shared):
    shared.require(re.search(r'^mod collective;', (ROOT / USER_READ).read_text(), re.M),
                   'user_read no longer declares the collective module')
    shared.require(re.search(r'#\[path = "borrowed.rs"\]\s*mod borrowed;',
                             (ROOT / COLLECTIVE).read_text()),
                   'collective no longer includes borrowed.rs')
    borrowed = test_names(BORROWED, BORROWED_FILTER, shared)
    shared.require({name.rsplit('::', 1)[1] for name in borrowed} == BORROWED_TESTS,
                   'borrowed tests differ from the expected policy inventory')
    witness = test_names(WITNESS, WITNESS_FILTER, shared)
    shared.require({name.rsplit('::', 1)[1] for name in witness} == WITNESS_TESTS,
                   'expected exactly the five dynamic witness tests; update inventory if changed')
    return {BORROWED_FILTER: borrowed, WITNESS_FILTER: witness}


def policy_cases(defaults):
    defaults = [name for name in defaults if not name.startswith('transaction-cc-')]
    if 'transaction-mvcc' in defaults:
        raise ValueError('single-version checks require defaults without transaction-mvcc')
    modes = [(policy, False, selector) for policy in POLICIES
             for selector in (WITNESS_FILTER, BORROWED_FILTER)]
    modes.append(('optimistic-validation', True, BORROWED_FILTER))
    cases = []
    for policy, mvcc, selector in modes:
        features = list(dict.fromkeys(defaults + [
            'transaction-address-offset', 'transaction-gc-offset-moving',
            'transaction-gc-reference', 'transaction-gc-parallel', 'transaction-cc-' + policy,
        ] + (['transaction-mvcc'] if mvcc else [])))
        name = policy + ('-mvcc-' if mvcc else '-single-')
        name += 'borrowed' if selector == BORROWED_FILTER else 'witness'
        cases.append((name, features, selector))
    return cases


def check_output(text, expected):
    summaries = re.findall(r'test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;', text)
    tests = re.findall(r'^test (\S+) \.\.\. (.+)$', text, re.M)
    passed = (len(summaries) == 1
              and summaries[0] == ('ok', str(len(expected)), '0', '0')
              and len(tests) == len(expected)
              and {name for name, _ in tests} == set(expected)
              and all(status == 'ok' for _, status in tests))
    return passed, summaries, [{'name': name, 'status': status} for name, status in tests]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--target-dir', type=Path, required=True)
    args = parser.parse_args()
    shared_path = Path(__file__).with_name('run.py')
    # Hash before loading, then recheck after loading and after every Cargo run.
    runner_bytes = Path(__file__).read_bytes()
    shared_bytes = shared_path.read_bytes()
    shared = load_shared()
    runners = {str(path.resolve()): shared.sha(path) for path in (Path(__file__), shared_path)}
    shared.require(Path(__file__).read_bytes() == runner_bytes
                   and shared_path.read_bytes() == shared_bytes, 'runner changed during import')
    before = shared.qualified_inventory(ROOT)
    revision = shared.git(ROOT, 'rev-parse', 'HEAD')
    expected = expected_tests(shared)
    defaults = tomllib.loads((ROOT / 'crates/wasmtime/Cargo.toml').read_text())['features']['default']
    cases = policy_cases(defaults)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = dict(source_commit=revision, source_sha256=before,
                  source_inventory_sha256=shared.inventory_digest(before),
                  runner_sha256=runners[str(Path(__file__).resolve())],
                  shared_runner_sha256=runners[str(shared_path.resolve())],
                  expected_tests=expected, cases=[], passed=False)
    shared.save(output / 'results.json', report)
    for name, features, selector in cases:
        command = ['cargo', 'test', '--offline', '--locked', '--no-default-features',
                   '--color', 'never', '-j4', '--target-dir', str(args.target_dir.resolve()),
                   '-p', 'wasmtime', '--lib', '--features', ','.join(features),
                   selector, '--', '--test-threads=4', '--format', 'pretty', '--color', 'never']
        print('START ' + name, flush=True)
        log = output / (name + '.log')
        start = time.monotonic()
        with log.open('xb') as stream:
            result = subprocess.run(command, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT)
        data = log.read_bytes()
        text = data.decode(errors='replace')
        stable = (shared.qualified_inventory(ROOT) == before
                  and shared.git(ROOT, 'rev-parse', 'HEAD') == revision)
        runners_stable = all(shared.sha(path) == digest for path, digest in runners.items())
        exercised, summaries, observed = check_output(text, expected[selector])
        passed = result.returncode == 0 and stable and runners_stable and exercised
        compressed = log.with_suffix('.log.gz')
        compressed.write_bytes(gzip.compress(data, mtime=0))
        receipt = dict(case=name, command=command, features=features, selector=selector,
                       seconds=time.monotonic() - start, exit_code=result.returncode,
                       source_stable=stable, runners_stable=runners_stable, passed=passed,
                       expected_tests=expected[selector], tests=observed, summaries=summaries,
                       log_sha256=shared.sha(log), archived_log=compressed.name,
                       gzip_sha256=shared.sha(compressed))
        report['cases'].append(receipt)
        shared.save(output / 'results.json', report)
        print(json.dumps(receipt), flush=True)
        if not passed:
            print(text[-12000:], flush=True)
            return 1
    report['passed'] = True
    shared.save(output / 'results.json', report)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
