#!/usr/bin/env python3
"""Verify a portable frozen GC completion archive using only Python's stdlib.

No Cargo, native executable, original cache, or Git checkout is needed. This
checks evidence and recorded source bindings, not executable reconstruction.
The adjacent index.json is an integrity manifest, not an external signature.
"""
import argparse
import contextlib
import gzip
import hashlib
import importlib.util
import json
import posixpath
from pathlib import Path, PurePosixPath
import re
import shutil
import sys
import tempfile

sys.dont_write_bytecode = True
FORMAT = 'transaction-gc-interruption-v4'
SCHEMA = 'wasmtime-gc-autopilot-completion-v1'
FINAL = (
    'late-array-mvcc', 'late-graphs-mvcc', 'phase-boundaries-mvcc',
    'late-array-default', 'late-graphs-default', 'normal-release-512',
    'normal-release-4096', 'normal-release-interleaved-16384',
)
SUITES = ('full-mvcc-final', 'full-default-final')
QUALIFIED = FINAL + ('smoke-phases',)
SOURCE_FILES = ('audit_interruption.py', 'audit_interruption_tests.py', 'interruption.md')
PHASES = ['closing', 'sealed', 'relocated', 'retired']
QUALIFICATION = {
    'name': 'finite_native_v4_autopilot_completion',
    'final_native_labels': list(FINAL),
    'final_library_suites': list(SUITES),
    'ledger_audit_only_labels': ['smoke-phases'],
    'scope': 'Finite single-Store host-boundary workloads on actual mapped files; '
             'child process exits and injected native I/O errors; strict v4 '
             'accounting including mandatory selected PGC dependency closure.',
    'smoke_phases': 'Exact historical ledger qualifies for its current strict '
                    'plain audit and final negative-control input only. Its '
                    'historical source binding is not current-source native '
                    'qualification; phase-boundaries-mvcc supplies that evidence.',
    'superseded': 'All other datasets and successful development runs are '
                  'development/superseded. Old draft-v4 datasets are preserved '
                  'without invoking the current auditor on them. The '
                  'before-deep-promotion- files retain the pre-fix evidence '
                  'without current-source qualification or current audit replay. '
                  'The before-call-limit-diagnostic- files likewise retain '
                  'superseded runs without qualifying the final source window.',
    'product_promotion_fix': 'The larger release workload exposed an actual '
                            'transactional graph-promotion recursion stack overflow '
                            'during seed, before GC. Final native qualification '
                            'requires rerunning all eight matrices and both suites '
                            'in the source window containing the iterative product '
                            'promotion repair. This is a product change, not only '
                            'test instrumentation; it does not extend or change '
                            'the GC persistent protocol. Deep-seed reproductions '
                            'and debugger logs are diagnostic NONPASS evidence.',
    'array_history_sampling': 'Final late-array matrices sample history every '
                              '256 batches to reduce observer cost; configured '
                              'marking, batch, recovery and phase cut requirements '
                              'remain enforced independently of history sampling.',
    'v4_unavailable_fields': 'The v4 keys are unchanged. Corrected reason text '
                             'clarifies that older unavailable fields describe '
                             'conservative global/unscoped totals, while scoped '
                             'native and trace measurements remain available.',
    'driver_call_limit_diagnostics': 'The final harness emits drive_exhausted '
                                     'checkpoint/trace/retirement diagnostics before '
                                     'failing on MAX_CALLS; successful v4 records '
                                     'are unchanged. The largest release run uses '
                                     'MAX_CALLS=1000000, a driver call guard, not '
                                     'a public GC budget or protocol change. '
                                     'Failure ledgers remain nonqualifying and '
                                     'are not replayed by the strict auditor, '
                                     'which rejects the diagnostic record. Final '
                                     'binary grouping and source hashes must '
                                     'cover the harness diagnostic source change.',
}
LIMITS = [
    'Recorded rustc depfile content hashes and feature/profile binary grouping '
    'are checked. This is not a hermetic dependency-build proof, executable '
    'reconstruction, or independent execution of the native binary.',
    'Source HEAD and dirty status are informational; dirty documentation is allowed.',
    'Process-cold opens may use a warm OS page cache. GC/open API timers exclude '
    'compiler, separately scheduled census/oracle/ledger work and process startup; '
    'native/trace/retirement observers inside those APIs add overhead to durations. '
    'Whole-run wall times include build and orchestration where applicable.',
    'Normal release workloads are instrumented, not production-throughput '
    'measurements. Their two arm labels denote separate replications of the same '
    'no-cut workload, not a crash-versus-uninterrupted comparison.',
    'Older global unavailable fields are conservative unscoped totals; they do '
    'not imply absence of the new scoped native and trace measurements.',
    'No hardware power-cut, device-traffic, TB-scale, hard latency/resource bound '
    'or general release-throughput qualification. Occupancy peaks are sampled.',
    'Object payloads are not independently replayed from these ledgers. Preserve '
    'each reproduced auditor result and its detailed limits.',
    'Perf reports are diagnostic/nonqualification only; raw perf data is excluded.',
    'Hashes detect byte changes relative to index.json; the manifest is not signed.',
]


def check(condition, message):
    if not condition:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def stream_hash(stream):
    digest, size = hashlib.sha256(), 0
    for chunk in iter(lambda: stream.read(1024 * 1024), b''):
        digest.update(chunk)
        size += len(chunk)
    return digest.hexdigest(), size


def file_hash(path):
    with path.open('rb') as stream:
        return stream_hash(stream)[0]


def safe_name(name):
    check(isinstance(name, str) and name not in ('', '.', '..') and
          '/' not in name and '\\' not in name, 'unsafe artifact name: ' + repr(name))
    return name


def digest_value(value):
    check(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value),
          'invalid SHA-256: ' + repr(value))
    return value


def raw_perf_name(name):
    # Even a diagnostic named perf.data-report.log is still a log to preserve.
    if PurePosixPath(name).suffix in ('.log', '.jsonl', '.txt', '.md', '.json', '.py', '.report'):
        return False
    return name.endswith('.data') or name.startswith('perf.data') or '.data.' in name


def deep_seed_diagnostic(name):
    return any(token in name.lower() for token in (
        'stack-reproduction', 'deep-seed', 'deepseed', 'deep-promotion-repro',
        'largearray-stall-diagnostic'))


class Evidence:
    """Access preserved originals by their original basename, without cache paths."""
    def __init__(self, root, originals):
        self.root, self.originals = root, originals
        self.by_name = {}
        for artifact, metadata in originals.items():
            safe_name(artifact)
            name = safe_name(metadata['original_name'])
            check(name not in self.by_name, 'duplicate original: ' + name)
            self.by_name[name] = artifact

    @contextlib.contextmanager
    def open(self, name):
        artifact = self.by_name[name]
        opener = gzip.open if self.originals[artifact]['compression'] == 'gzip' else open
        with opener(self.root / artifact, 'rb') as stream:
            yield stream

    def blob(self, name):
        with self.open(name) as stream:
            return stream.read()

    def json(self, name):
        return json.loads(self.blob(name))

    def header(self, name):
        with self.open(name) as stream:
            return json.loads(stream.readline())

    def original_hash(self, name):
        return self.originals[self.by_name[name]]['sha256']


def portable_inputs(binding, source_root):
    result = {}
    root = PurePosixPath(posixpath.normpath(source_root))
    check(root.is_absolute(), 'source root at freeze must be absolute')
    inputs = binding['compiled_inputs']
    check(isinstance(inputs, dict) and bool(inputs), 'empty compiled inputs')
    check(type(binding['compiled_input_count']) is int and
          binding['compiled_input_count'] == len(inputs), 'compiled input count')
    for name, digest in inputs.items():
        path = PurePosixPath(posixpath.normpath(name))
        if path.is_absolute():
            path = path.relative_to(root)
        check(path.parts and '..' not in path.parts and not path.is_absolute(),
              'compiled input outside source root: ' + name)
        normalized = path.as_posix()
        digest_value(digest)
        check(normalized not in result or result[normalized] == digest,
              'conflicting compiled input aliases: ' + normalized)
        result[normalized] = digest
    return result


def group_for(label):
    if label.startswith('normal-release-'):
        return 'mvcc/release'
    return 'default/debug' if 'default' in label else 'mvcc/debug'


def command_group(record):
    command = record['command']
    check(isinstance(command, list) and all(isinstance(x, str) for x in command),
          'invalid run command')
    before = command[:command.index('--')] if '--' in command else command
    features = []
    for i, token in enumerate(before):
        if token in ('--features', '-F'):
            features.extend(re.split(r'[, ]+', before[i + 1]))
        elif token.startswith('--features='):
            features.extend(re.split(r'[, ]+', token.split('=', 1)[1]))
    mode = 'mvcc' if 'transaction-mvcc' in features else 'default'
    profile = 'release' if '--release' in before else 'debug'
    check(record.get('mode') == mode and record.get('profile', profile) == profile,
          'run feature/profile metadata mismatch: ' + record['label'])
    return mode + '/' + profile


def rust_pass(log):
    results = re.findall(r'^test result: (\w+)\. (\d+) passed; (\d+) failed;', log, re.M)
    return bool(results) and all(kind == 'ok' and int(failed) == 0
                                 for kind, _, failed in results) and any(
                                     int(passed) > 0 for _, passed, _ in results)


def check_header(label, header):
    check(header.get('record') == 'run' and header.get('format') == FORMAT,
          label + ': strict v4 header required')
    if label == 'smoke-phases':
        check(header['phase_cuts'] == PHASES and header['transaction_mvcc'] is True and
              not header['recovery_interruption'].startswith('requested:'),
              'smoke-phases must use a plain audit with recovery cuts disabled')
        return False
    group = group_for(label)
    check(header['transaction_mvcc'] is (not group.startswith('default')),
          label + ': ledger feature mismatch')
    check(header['debug_assertions'] is (not group.endswith('release')),
          label + ': ledger profile mismatch')
    if label.startswith('normal-release-'):
        normal = {'slice_bytes': 65536, 'slice_work': 1024, 'slices_per_batch': 8,
                  'metadata_work': 16384, 'max_slices': 1}
        check(header['gc'] == normal and all(type(v) is int for v in header['gc'].values()),
              label + ': exact normal public defaults and max_slices=1 required')
        check(header['gc_budget'] == 'normal' and header['restarts'] == 0 and
              header['mark_batch_cut'] is False and not header['phase_cuts'] and
              not header['recovery_interruption'].startswith('requested:'),
              label + ': normal release settings')
        nodes = 16384 if 'interleaved' in label else int(label.rsplit('-', 1)[1])
        check(header['nodes'] == nodes and header['reuse_rounds'] == 2,
              label + ': normal release size/reuse')
        check(header['array_len'] == {512: 8192, 4096: 32768, 16384: 131072}[nodes] and
              header['cases'] == (['largearray'] if nodes == 16384 else ['chain', 'shared-cycle', 'largearray']),
              label + ': normal release array size/cases')
        check(header['mvcc_interleaving'] is ('interleaved' in label),
              label + ': normal release interleaving')
        if label == 'normal-release-interleaved-16384':
            check(header['max_calls'] == 1000000,
                  label + ': largest-run driver call guard must be 1000000')
        return False
    check(header['gc_budget'] == 'stress', label + ': stress budget required')
    if label == 'phase-boundaries-mvcc':
        check(header['phase_cuts'] == PHASES and header['mvcc_interleaving'] is True and
              header['restarts'] == 2 and header['mark_batch_cut'] is True and
              header['cases'] == ['shared-cycle'] and header['min_work_per_exit'] == 64 and
              not header['recovery_interruption'].startswith('requested:'),
              label + ': phase boundary settings')
        return False
    check(header['restarts'] == 4 and header['mark_batch_cut'] is True and
          header['recovery_interruption'].startswith('requested:') and
          not header['phase_cuts'], label + ': late cut settings')
    check(header['cases'] == (['largearray'] if 'array' in label else ['chain', 'shared-cycle']),
          label + ': case selection')
    check(header['mvcc_interleaving'] is label.endswith('-mvcc'),
          label + ': interleaving setting')
    check(header['min_work_per_exit'] == (2048 if 'array' in label else 120),
          label + ': minimum committed work per late exit')
    if 'array' in label:
        check(header['history_every_batches'] == 256,
              label + ': final array history sampling must be every 256 batches')
    return True


def negative_controls(evidence):
    n = evidence.json('final-negative-controls.json')
    count = n['tests']
    check(type(count) is int and count > 0 and type(n['exit_code']) is int and
          n['exit_code'] == 0 and type(n['skipped']) is int and n['skipped'] == 0,
          'final controls must pass with zero skips')
    check(n['source_and_ledger_hashes_unchanged'] is True,
          'negative-control freshness not established')
    for key, expected in (('passed', count), ('failed', 0), ('errors', 0)):
        if key in n:
            check(type(n[key]) is int and n[key] == expected, 'negative controls: ' + key)
    check(n['source_ledger'] == 'smoke-phases.jsonl' and
          n['log'] == 'final-negative-controls.log', 'negative-control input/log identity')
    for field, name in (
        ('source_ledger_sha256', 'smoke-phases.jsonl'),
        ('auditor_sha256', 'audit_interruption.py'),
        ('tests_sha256', 'audit_interruption_tests.py'),
        ('interruption_doc_sha256', 'interruption.md'),
        ('log_sha256', 'final-negative-controls.log'),
    ):
        check(digest_value(n[field]) == evidence.original_hash(name),
              'stale negative-control hash: ' + name)
    command = n['command']
    check(isinstance(command, list) and len(command) == 3 and
          Path(command[1]).name == 'audit_interruption_tests.py' and
          Path(command[2]).name == 'smoke-phases.jsonl', 'negative-control command')
    log = evidence.blob(n['log']).decode('utf-8')
    counts = re.findall(r'^Ran (\d+) tests? in .+$', log, re.M)
    check(counts == [str(count)] and re.findall(r'^OK\s*$', log, re.M) and
          not re.search(r'\b(?:skipped|FAILED|FAIL:|ERROR:)\b', log, re.I),
          'negative-control log must show all tests passed and zero skips')
    # Verify richer provenance too when supplied by the control runner.
    if 'source_hashes_before' in n:
        before = n['source_hashes_before']
        check(before == n['source_hashes_after'] and n['source_hashes_unchanged'] is True,
              'negative-control before/after source mismatch')
        for name, digest in before.items():
            check(digest == evidence.original_hash(Path(name).name),
                  'negative-control extra input hash mismatch: ' + name)
    return n


def summarize(evidence, source_root):
    records = [json.loads(line) for line in evidence.blob('runs.jsonl').splitlines()]
    by_label, runs = {}, []
    for record in records:
        label = safe_name(record['label'])
        check(label not in by_label, 'duplicate run label: ' + label)
        by_label[label] = record
        log_name = label + '.log'
        check(Path(record['log']).name == log_name, 'run log identity: ' + label)
        check(digest_value(record['log_sha256']) == evidence.original_hash(log_name),
              'original run log hash: ' + label)
        log = evidence.blob(log_name).decode('utf-8', errors='replace')
        stopped = label + '-stop.json' in evidence.by_name
        diagnostic = deep_seed_diagnostic(label)
        passed = type(record['exit_code']) is int and record['exit_code'] == 0 and rust_pass(log) and not stopped and not diagnostic
        final = label in FINAL + SUITES
        if final or label == 'smoke-phases':
            check(passed, 'required run is NONPASS: ' + label)
        runs.append({
            **record, 'result': 'PASS' if passed else 'NONPASS',
            'qualification': ('final_native' if label in FINAL else
                              'final_library_suite' if label in SUITES else
                              'historical_ledger_audit_and_controls_only' if label == 'smoke-phases' else
                              'diagnostic_nonqualification' if diagnostic else
                              'development_superseded'),
            'termination_record': label + '-stop.json' if stopped else None,
        })
    for label in FINAL + SUITES + ('smoke-phases',):
        check(label in by_label, 'missing final completed run: ' + label)
    final_bindings, groups = [], {}
    for label in FINAL + SUITES:
        record = by_label[label]
        group = group_for(label)
        check(command_group(record) == group, 'wrong feature/profile group: ' + label)
        b = evidence.json(label + '-compiled-sources.json')
        check(b['label'] == label, 'source binding label mismatch: ' + label)
        binary = digest_value(b['binary_sha256'])
        digest_value(b['depfile_sha256'])
        inputs = portable_inputs(b, source_root)
        running = re.findall(r'^\s*Running unittests .*?\(([^\n]+)\)\s*$',
                             evidence.blob(label + '.log').decode('utf-8'), re.M)
        check(running == [b['binary']], 'run log/binding binary identity: ' + label)
        check('/' + group.split('/')[1] + '/' in b['binary'],
              'binary path/profile mismatch: ' + label)
        if group in groups:
            check(groups[group]['binary_sha256'] == binary and
                  groups[group]['compiled_inputs'] == inputs,
                  'binary or compiled input grouping mismatch: ' + group)
        else:
            groups[group] = {'binary_sha256': binary, 'compiled_inputs': inputs}
        groups[group].setdefault('labels', []).append(label)
        final_bindings.append({'label': label, 'group': group,
                               'binding': label + '-compiled-sources.json',
                               'binary_sha256': binary,
                               'compiled_input_count': b['compiled_input_count'],
                               'normalized_input_count': len(inputs)})
    check(len({g['binary_sha256'] for g in groups.values()}) == 3,
          'feature/profile groups must have distinct binaries')
    matrices = []
    for label in QUALIFIED:
        header = evidence.header(label + '.jsonl')
        require_cuts = check_header(label, header)
        if label in FINAL:
            check(header['test_binary'] == evidence.json(label + '-compiled-sources.json')['binary'],
                  'ledger/binding binary identity: ' + label)
        audit = evidence.json(label + '-audit.json')
        check(audit['audit'] == 'PASS' and audit['format'] == FORMAT and
              audit['qualification'] == 'V4_ledger_audit', label + ': final audit verdict')
        matrices.append({'label': label, 'ledger_sha256': evidence.original_hash(label + '.jsonl'),
                         'audit_file': label + '-audit.json', 'require_cuts': require_cuts,
                         'qualification': 'final_native' if label in FINAL else 'historical_ledger_audit_only',
                         'arm_interpretation': 'separate_no_cut_replications' if label.startswith('normal-release-')
                         else 'configured_interruption_comparison',
                         'settings': header, 'record_counts': audit['record_counts'],
                         'audit_limits': audit['limits']})
    logs = []
    for name in sorted(n for n in evidence.by_name if n.endswith('.log')):
        label = name[:-4]
        text = evidence.blob(name).decode('utf-8', errors='replace')
        qualified_audit = label.endswith('-audit') and label[:-6] in QUALIFIED
        audit_pass = qualified_audit and bool(re.search(r'^Audit PASS \(V4_ledger_audit\):', text, re.M))
        if qualified_audit:
            check('AUDIT FAILURE' not in text and 'INCOMPLETE:' not in text,
                  'qualified audit log is NONPASS: ' + name)
        logs.append({'log': name + '.gz', 'original_sha256': evidence.original_hash(name),
                     'result': 'NONPASS' if deep_seed_diagnostic(name) else
                     next((r['result'] for r in runs if r['label'] == label),
                                    'PASS' if name == 'final-negative-controls.log' else
                                    'PASS' if audit_pass else 'NONPASS'),
                     'qualification': 'diagnostic_nonqualification' if deep_seed_diagnostic(name) else
                     'see_named_run_or_audit' if label in by_label or
                     name == 'final-negative-controls.log' or
                     (label.endswith('-audit') and label[:-6] in QUALIFIED) else
                     'development_or_unrecorded_nonqualification'})
    datasets = [{'ledger': name + '.gz', 'original_sha256': evidence.original_hash(name),
                 'qualification': 'strict_final_v4_audit' if name[:-6] in QUALIFIED else
                 'diagnostic_nonqualification_no_current_audit' if deep_seed_diagnostic(name) else
                 'development_superseded_no_current_audit' if name not in ('runs.jsonl', 'launches.jsonl') else
                 'execution_metadata'}
                for name in sorted(n for n in evidence.by_name if n.endswith('.jsonl'))]
    return {'format': SCHEMA, 'date': '2026-11-09', 'qualification': QUALIFICATION,
            'limits': LIMITS, 'runs': runs, 'logs': logs, 'datasets': datasets,
            'negative_controls': negative_controls(evidence), 'matrices': matrices,
            'diagnostic_nonqualification_artifacts': sorted(
                name for name in evidence.by_name
                if 'perf' in name.lower() or name.startswith('protection-long') or
                deep_seed_diagnostic(name)),
            'final_sourcebindings': final_bindings, 'feature_profile_groups': groups}


def compare_current_sources(groups, source_root):
    checked = {}
    for group in groups.values():
        for name, digest in group['compiled_inputs'].items():
            check(name not in checked or checked[name] == digest,
                  'conflicting compiled input hashes: ' + name)
            if name not in checked:
                check(file_hash(source_root / name) == digest, 'current compiled input mismatch: ' + name)
                checked[name] = digest
    return len(checked)


def verify(root, current_source_root=None, progress=print):
    index = json.loads((root / 'index.json').read_bytes())
    check(index['format'] == SCHEMA, 'archive schema')
    check(index['compiled_inputs_match_at_freeze'] is True and
          index['executable_reconstruction_claim'] is False, 'source binding claim scope')
    files = index['files_sha256']
    for name, digest in files.items():
        safe_name(name)
        digest_value(digest)
    check({p.name for p in root.iterdir()} == set(files) | {'index.json'},
          'archive inventory differs from manifest (including directories)')
    for name, digest in files.items():
        path = root / name
        check(path.is_file() and not path.is_symlink(), 'non-regular artifact: ' + name)
        check(file_hash(path) == digest, 'artifact hash mismatch: ' + name)
    check(set(index['originals']) == set(files) - {'runs.json'}, 'original-byte inventory')
    for artifact, metadata in index['originals'].items():
        safe_name(metadata['original_name'])
        check(metadata['compression'] in ('gzip', 'none'), 'unknown compression')
        name = metadata['original_name']
        compressed = name.endswith(('.log', '.jsonl'))
        check(metadata['compression'] == ('gzip' if compressed else 'none') and
              artifact == name + ('.gz' if compressed else ''), 'original artifact naming')
        check(not raw_perf_name(name),
              'raw perf data must not be archived')
        opener = gzip.open if compressed else open
        with opener(root / artifact, 'rb') as stream:
            digest, size = stream_hash(stream)
        check(digest == digest_value(metadata['sha256']) and size == metadata['bytes'],
              'decompressed/original byte mismatch: ' + artifact)
    evidence = Evidence(root, index['originals'])
    summary = summarize(evidence, index['source_root_at_freeze'])
    check(summary == json.loads((root / 'runs.json').read_bytes()), 'runs.json summary mismatch')
    progress('Verified artifact hashes, original bytes, controls, and source-binding groups.')
    spec = importlib.util.spec_from_file_location('frozen_gc_interruption_auditor', root / 'audit_interruption.py')
    auditor = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(auditor)
    with tempfile.TemporaryDirectory(prefix='gc-completion-verify-') as directory:
        for m in summary['matrices']:
            label = m['label']
            progress('Reproducing strict final v4 audit: ' + label)
            ledger = Path(directory) / (label + '.jsonl')
            with evidence.open(label + '.jsonl') as src, ledger.open('wb') as dst:
                shutil.copyfileobj(src, dst)
            actual = auditor.audit(ledger, require_cuts=m['require_cuts'])
            expected = evidence.json(m['audit_file'])
            check('ledger' in actual and 'ledger' in expected, 'audit pathname field missing')
            actual.pop('ledger')
            expected.pop('ledger')
            check(actual == expected, 'reproduced audit deep-equality mismatch: ' + label)
            # Mandatory closure evidence is checked by the frozen strict auditor.
            for arm in actual['arms']:
                samples = arm['measurements']['pgc_dependency_closure_samples']
                check(bool(samples) and all('complete' in s and 'selected_manifest_ref' in s
                                           for s in samples), label + ': missing PGC closure samples')
            ledger.unlink()
    if current_source_root is not None:
        count = compare_current_sources(summary['feature_profile_groups'], current_source_root)
        progress('Compared ' + str(count) + ' compiled inputs with current source root.')
    progress('Verified ' + str(len(files)) + ' artifacts and reproduced ' +
             str(len(QUALIFIED)) + ' qualified strict v4 audits. No executable reconstruction claim.')
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archive-root', type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument('--current-source-root', type=Path,
                        help='also compare depfile input content with this source tree')
    args = parser.parse_args()
    try:
        verify(args.archive_root.resolve(), args.current_source_root)
    except (ValueError, OSError, KeyError, TypeError, AssertionError, EOFError) as error:
        print('EVIDENCE NONPASS: ' + str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
