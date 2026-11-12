"""Synthetic contract tests only: never execute a binary, Cargo or a profiler."""
import contextlib
import copy
import io
import json
import math
from pathlib import Path
import shutil
import sys
import tempfile
import types
from unittest.mock import patch

PACKAGE = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE))
import analyze
import compare
import report
import qualify


def put(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + '\n')


def get(path):
    return json.loads(path.read_text())


def rejects(action, message):
    try:
        action()
    except ValueError as error:
        assert message in str(error), str(error)
    else:
        raise AssertionError('accepted invalid input: ' + message)


args = types.SimpleNamespace(workloads='1:0,1:1,1:8,1:64', parents='1', updates='0,1,8,64')
assert compare.parse_workloads(args) == [(1, 0), (1, 1), (1, 8), (1, 64)]
args.workloads = None
assert compare.parse_workloads(args) == [(1, 0), (1, 1), (1, 8), (1, 64)]
for bad in ('1:-1', '0:0', '1:0,1:0'):
    args.workloads = bad
    rejects(lambda: compare.parse_workloads(args), 'duplicate' if bad.count(',') else 'positive parents')
analyze.verify_samples(dict(count=0, latency_ns=[], total_ns=0, wall_loop_ns=1), 0, 'empty writes')
print('PASS explicit/product histories 0/1/8/64; reject negative/duplicate workloads; empty samples')

assert compare.DEFAULT_REFERENCE.name == 'offset-mutator-fastpath-control-2026-11-12'
assert {'crates', 'cranelift', 'winch', 'pulley', 'sys', 'sysroot', 'proto',
        'tests/transaction_gc_tla', '.cargo', 'rust-toolchain.toml'} <= set(compare.GUARDED)
calls = []
def source_capture(command, cwd=None):
    calls.append((command, cwd))
    return '' if command[1] == 'status' else 'SYNTHETIC REVISION'
with patch.object(compare, 'capture', source_capture):
    compare.source_identity(Path('/synthetic-root'))
assert calls[0][0][4:] == compare.GUARDED
with patch.object(compare, 'capture', lambda command, cwd=None: ' M tests/transaction_gc_tla/new_model.tla'):
    rejects(lambda: compare.source_identity(Path('/synthetic-root')), 'runtime source is dirty')

wat = (PACKAGE / 'fixtures/graph.wat').read_text()
precast = wat.split('(tfunc (export "repeat_child_precast")', 1)[1].split(';; Outside every timed', 1)[0]
before_loop, inside_loop = precast.split('(loop $read', 1)
assert '(local $child (tref null read $Child))' in before_loop
assert before_loop.count('tref.cast_read') == 1
assert 'tref.cast_read' not in inside_loop and 'tglobal.get' not in inside_loop
assert '(tstruct.get $Child 0 (local.get $child))' in inside_loop
print('PASS mutator baseline path; recursive model/sys/compiler guards; precast scalar loop shape')

with tempfile.TemporaryDirectory(prefix='SYNTHETIC-mutator-qualification-') as temporary:
    base = Path(temporary)
    commands = []
    def qualify_run(command, cwd, stdout, stderr):
        commands.append(command)
        count = 2 if '--test' in command else 1
        stdout.write(b'test result: ok. 4 passed; 0 failed; 0 ignored;\n' * count)
        return types.SimpleNamespace(returncode=0)
    def qualification(output, runner, cases=()):
        argv = ['qualify.py', '--output', str(output), '--target-dir', str(base / 'NEVER-USED-TARGET')]
        for case in cases:
            argv.extend(['--case', case])
        with patch.object(sys, 'argv', argv), patch.object(qualify, 'inventory', lambda: {}), \
             patch.object(qualify.subprocess, 'check_output', lambda *a, **kw: 'SYNTHETIC-REVISION'), \
             patch.object(qualify.subprocess, 'run', runner), contextlib.redirect_stdout(io.StringIO()):
            return qualify.main()
    assert qualification(base / 'all-nine', qualify_run) == 0
    qualified = get(base / 'all-nine/qualification.json')
    hook_name = 'library-offset-mvcc-call-hook'
    hooks = [x for x in qualified['cases'] if x['case'] == hook_name]
    libraries = [x for x in qualified['cases'] if x['case'].startswith('library-') and x['case'] != hook_name]
    natives = [x for x in qualified['cases'] if x['case'].startswith('native-')]
    assert qualified['passed'] and len(qualified['cases']) == len(commands) == len(libraries) + len(natives) + len(hooks)
    assert len(libraries) == len(natives) == 4
    assert len(hooks) == 1
    hook = hooks[0]
    assert hook['command'][hook['command'].index('-p'):] == [
        '-p', 'wasmtime', '--lib', 'mutator', '--', '--test-threads=4']
    required_features = {'transaction-address-offset', 'transaction-gc-offset-moving',
        'transaction-gc-reference', 'transaction-gc-parallel', 'transaction-mvcc', 'call-hook'}
    assert set(hook['command'][hook['command'].index('--features') + 1].split(',')) == required_features
    assert all('--lib' in x['command'] and '--test' not in x['command'] for x in libraries)
    assert all('call-hook' not in x['command'][x['command'].index('--features') + 1].split(',')
               for x in libraries + natives)
    assert {x['case'] for x in natives} == {
        'native-' + moving + '-' + visibility for moving in ('moving', 'nonmoving')
        for visibility in ('single', 'mvcc')}
    for receipt in natives:
        assert receipt['test_targets'] == ['transaction_offset_forward_chain', 'transaction_offset_mutator']
        assert receipt['command'].count('--test') == receipt['expected_summaries'] == 2
        assert receipt['summaries_complete'] and receipt['native_tests_exercised']
        assert len(receipt['results']) == 2
        assert receipt['command'][-3:] == ['--', '--nocapture', '--test-threads=1']
    def incomplete(command, cwd, stdout, stderr):
        stdout.write(b'test result: ok. 4 passed; 0 failed; 0 ignored;\n')
        return types.SimpleNamespace(returncode=0)
    assert qualification(base / 'missing-summary', incomplete, ['native-nonmoving-single']) == 1
    assert not get(base / 'missing-summary/qualification.json')['passed']
    def failed(command, cwd, stdout, stderr):
        stdout.write(b'test result: ok. 4 passed; 0 failed; 0 ignored;\n'
                     b'test result: FAILED. 3 passed; 1 failed; 0 ignored;\n')
        return types.SimpleNamespace(returncode=1)
    assert qualification(base / 'failed-mutator', failed, ['native-moving-mvcc']) == 1
    def empty(command, cwd, stdout, stderr):
        stdout.write(b'test result: ok. 4 passed; 0 failed; 0 ignored;\n'
                     b'test result: ok. 0 passed; 0 failed; 0 ignored;\n')
        return types.SimpleNamespace(returncode=0)
    assert qualification(base / 'empty-mutator', empty, ['native-nonmoving-mvcc']) == 1
    def empty_hook(command, cwd, stdout, stderr):
        stdout.write(b'test result: ok. 0 passed; 0 failed; 0 ignored;\n')
        return types.SimpleNamespace(returncode=0)
    assert qualification(base / 'empty-call-hook', empty_hook, [hook_name]) == 1
    print('PASS nine mocked qualification profiles: original eight preserved, filtered offset/moving/MVCC call-hook profile added; missing/failed/empty suites rejected')

with tempfile.TemporaryDirectory(prefix='SYNTHETIC-offset-driver-overlay-') as temporary:
    base = Path(temporary)
    candidate, reference = base / 'candidate', base / 'reference'
    source, target = candidate / compare.RELATIVE, reference / compare.RELATIVE
    for root in (candidate, reference):
        for name in ('Cargo.toml', 'Cargo.lock', 'src/lib.rs', 'crates/runtime.rs'):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('RUNTIME SENTINEL ' + name)
    for directory in (source, target):
        (directory / 'src').mkdir(parents=True)
        (directory / 'fixtures').mkdir()
    (source / 'Cargo.toml').write_text('[package]\nname = "synthetic-driver"\nversion = "0.1.0"\n')
    (source / 'src/main.rs').write_text('SYNTHETIC NEW HARNESS; NEVER COMPILED')
    (source / 'fixtures/graph.wat').write_text('SYNTHETIC NEW FIXTURE')
    (source / 'Cargo.lock').write_text('SYNTHETIC COMMON LOCK')
    (target / 'Cargo.toml').write_text('OLD TRACKED DRIVER')
    (target / 'src/main.rs').write_text('OLD TRACKED HARNESS')
    (target / 'src/bin').mkdir()
    (target / 'src/bin/obsolete.rs').write_text('OBSOLETE AUTO-DISCOVERED TARGET')
    (target / 'fixtures/obsolete.wat').write_text('OBSOLETE FIXTURE')
    (target / 'build.rs').write_text('OBSOLETE AUTO-DISCOVERED BUILD SCRIPT')
    (target / 'README.md').write_text('PRESERVE NON-BUILD PACKAGE FILE')
    (target / 'compare.py').write_text('PRESERVE CONTROL SCRIPT')
    runtime = {path: compare.sha(path) for root in (candidate, reference)
               for name in ('Cargo.toml', 'Cargo.lock', 'src/lib.rs', 'crates/runtime.rs')
               for path in [root / name]}
    compare.overlay_common_driver(source, target)
    shutil.copyfile(source / 'Cargo.lock', target / 'Cargo.lock')
    assert compare.driver_hashes(source) == compare.driver_hashes(target)
    assert not (target / 'src/bin').exists() and not (target / 'build.rs').exists()
    assert not (target / 'fixtures/obsolete.wat').exists()
    assert (target / 'README.md').read_text() == 'PRESERVE NON-BUILD PACKAGE FILE'
    assert (target / 'compare.py').read_text() == 'PRESERVE CONTROL SCRIPT'
    assert all(compare.sha(path) == digest for path, digest in runtime.items())
    compare.overlay_common_driver(source, target)  # Existing overlay is supported too.
    assert compare.driver_hashes(source) == compare.driver_hashes(target)
    (target / 'src/stale.rs').write_text('EXTRA INPUT')
    assert compare.driver_hashes(source) != compare.driver_hashes(target)
    compare.overlay_common_driver(source, target)
    print('PASS existing-package overlay: exact inventories/hashes, stale inputs removed, runtime and unrelated package files preserved')

    # Exercise build() end-to-end with process/tool operations replaced by mocks.
    # Six artifact files contain text, and are never compiled or executed.
    commands, guards = [], []
    target_dir = base / 'mock-target'
    def identity(root):
        assert all(compare.sha(path) == digest for path, digest in runtime.items())
        guards.append(root)
        return dict(root=str(root), revision='SYNTHETIC-' + root.name)
    def execute(command, cwd, log, env=None, timeout=1800):
        commands.append(command)
        log.write_text('MOCK ONLY: no command executed\n')
        if command[1] == 'generate-lockfile':
            (source / 'Cargo.lock').write_text('SYNTHETIC COMMON LOCK')
        else:
            binary = target_dir / 'release/synthetic-driver'
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_text('SYNTHETIC BINARY BINDING: NEVER EXECUTED')
        return dict(command=command, cwd=str(cwd), exit_code=0, log_sha256=compare.sha(log))
    build_args = types.SimpleNamespace(output=base / 'build', reference_root=reference,
        candidate_root=candidate, target_dir=target_dir, jobs=4)
    with patch.object(compare, 'HERE', source), patch.object(compare, 'source_identity', identity), \
         patch.object(compare, 'wasm_tools_identity', lambda root: dict(revision='SYNTHETIC-TOOLS')), \
         patch.object(compare, 'execute', execute), patch.object(compare, 'capture', lambda command, cwd=None: 'SYNTHETIC TOOL'):
        with contextlib.redirect_stdout(io.StringIO()):
            compare.build(build_args)
    built = get(base / 'build/build.json')
    assert len(built['artifacts']) == 6 and len(commands) == 7 and len(guards) == 4
    assert built['compilers']['reference'] == built['compilers']['candidate']
    assert built['common_driver_sha256'] == compare.driver_hashes(source) == compare.driver_hashes(target)
    assert all(compare.sha(path) == digest for path, digest in runtime.items())
    assert {(a['label'], a['visibility']) for a in built['artifacts']} == {
        (v, p) for v in compare.VARIANTS for p in ('single', 'mvcc')}
    print('PASS mock builder: existing control package overlaid, six artifact receipts, runtime guards before/after, common input equality')
    mismatch_args = copy.copy(build_args)
    mismatch_args.output = base / 'compiler-mismatch'
    with patch.object(compare, 'HERE', source), patch.object(compare, 'source_identity', identity), \
         patch.object(compare, 'compiler_identity', lambda root: dict(rustc=root.name, cargo='same', sysroot='same')):
        rejects(lambda: compare.build(mismatch_args), 'reference/candidate compilers differ')
    print('PASS builder rejects reference/candidate compiler mismatch before any build')

with tempfile.TemporaryDirectory(prefix='SYNTHETIC-offset-read-fastpath-contract-') as temporary:
    base = Path(temporary)
    campaign = base / 'campaign'
    campaign.mkdir()
    shutil.copyfile(PACKAGE / 'compare.py', campaign / 'runner.py')
    artifacts = []
    for variant in analyze.VARIANTS:
        for visibility in ('single', 'mvcc'):
            binary = base / (variant + '-' + visibility)
            binary.write_text('SYNTHETIC BINDING; THIS FILE IS NEVER EXECUTED')
            artifacts.append(dict(label=variant, visibility=visibility,
                addressing='table' if variant == 'object-table' else 'offset',
                binary=str(binary), binary_sha256=analyze.sha(binary)))
    build_path = base / 'build.json'
    put(build_path, dict(artifacts=artifacts,
        sources=dict(reference=dict(revision='104234e8f31634fb77f21b2c3ad43b0d33e0115d'),
                     candidate=dict(revision='SYNTHETIC-CANDIDATE')),
        common_driver_sha256={'synthetic': 'TEST-ONLY'}))
    put(campaign / 'host.json', dict(build_path=str(build_path), build_sha256=analyze.sha(build_path),
        runner_sha256=analyze.sha(PACKAGE / 'compare.py'), platform='SYNTHETIC TEST ONLY'))
    plan = dict(reads=2, repeat_reads=3, log_blocks=512, padding_fields=1, cpu=7, repetitions=2,
        scope='SYNTHETIC TEST ONLY', order='synthetic balanced order', cases=[])
    status = dict(enabled=False, maintenance_calls=0, completed_cycles=0, last_error=None)
    factors = {'baseline-offset': 10, 'optimized-offset': 2, 'object-table': 5}

    def samples(count, value):
        return dict(count=count, latency_ns=[value] * count, total_ns=count * value,
            wall_loop_ns=count * value + 1, p50_ns=value if count else None,
            p95_ns=value if count else None, max_ns=value if count else None)

    for visibility in ('single', 'mvcc'):
        for updates in (0, 1, 8, 64):
            for repetition in (1, 2):
                for variant in analyze.VARIANTS:
                    case_id = f'{visibility}-u{updates}-r{repetition}-{variant}'
                    case = dict(id=case_id, visibility=visibility, parents=3, updates=updates,
                                repetition=repetition, label=variant)
                    plan['cases'].append(case)
                    folder = campaign / 'cases' / case_id
                    folder.mkdir(parents=True)
                    factor = factors[variant] * repetition
                    value = 7 + updates
                    checksum = plan['repeat_reads'] * value + 3
                    mode = 'ObjectTable' if variant == 'object-table' else 'PersistentOffset'
                    arguments = dict(parents=3, updates=updates, reads=2, repeat_reads=3, trial=repetition,
                        phase='all', data_dir=str(campaign / 'stores' / case_id), padding_fields=1,
                        label=variant, log_blocks=512)
                    child_sample = dict(checksum=checksum, duration_ns=3 * factor)
                    read = dict(first_alias=dict(checksum=value, duration_ns=factor),
                        old_host_alias=dict(checksum=value, identity_and_child_alias_ok=True),
                        alias_per_transaction=samples(2, factor), child_per_transaction=samples(2, factor),
                        repeat_in_one_transaction=dict(iterations_per_transaction=3, expected_checksum=checksum,
                            alias=dict(checksum=checksum, duration_ns=3 * factor), child=child_sample,
                            child_precast=dict(checksum=checksum, duration_ns=2 * factor)),
                        zero_history_repeat_child=copy.deepcopy(child_sample) if updates == 0 else None,
                        automatic_gc=status, proc_self_io_delta=None if variant == 'object-table' else
                        dict(write_bytes=0, wchar=0))
                    raw = dict(schema='offset-chain-comparison-v1', ok=True, args=arguments,
                        build=dict(mvcc=visibility == 'mvcc', debug_assertions=False,
                            addressing='table' if variant == 'object-table' else 'offset', addressing_mode=mode,
                            compiled_components=f'concurrency_control: LockBased, addressing: {mode}, visibility: '
                                + ('Mvcc' if visibility == 'mvcc' else 'SingleVersion')),
                        fixture=dict(expected_final_value=value, wat_fnv1a64='SAME-SYNTHETIC-WAT', wat_bytes=123,
                            read_case='seeded-single-version' if updates == 0 else 'post-update-alias'),
                        writes=dict(commits=updates, native_calls=samples(updates, factor),
                                    proc_self_io_delta=dict(write_bytes=0)),
                        reads=read, reopened_reads=copy.deepcopy(read),
                        validation=[dict(stage=stage, ok=True, distinct_parents=True, all_fields_checked=True,
                            live_objects=5) for stage in ('initialized', 'after_updates_and_reads',
                            'reopened_before_gc', 'after_gc', 'reopened_after_gc')],
                        gc=dict(complete=True, transactions_allowed=True, marked_objects=5,
                                native_calls=samples(1, factor)), automatic_gc_final=status,
                        setup=dict(pre_gc_reopen=dict(store_open_total_ns=factor)),
                        storage=dict(update_logical_growth_bytes=0),
                        memory=dict(snapshots=dict(before_updates=None if variant == 'object-table' else
                            dict(VmRSS=1000 * factor, RssAnon=500 * factor, RssFile=500 * factor))))
                    put(folder / 'stdout.json', raw)
                    (folder / 'stderr.log').write_text('')
                    artifact = next(a for a in artifacts if (a['label'], a['visibility']) == (variant, visibility))
                    put(folder / 'receipt.json', dict(case=case, exit_code=0,
                        stdout_sha256=analyze.sha(folder / 'stdout.json'),
                        stderr_sha256=analyze.sha(folder / 'stderr.log'), binary_sha256=artifact['binary_sha256']))
                    put(folder / 'validated.json', dict(case=case, status='native-contract-passed',
                        stdout_sha256=analyze.sha(folder / 'stdout.json'),
                        validator_sha256=analyze.sha(PACKAGE / 'compare.py')))

    def save_plan(value):
        put(campaign / 'plan.json', value)
        put(campaign / 'completion.json', dict(status='all-native-processes-passed', cases=len(value['cases']),
            build_sha256=analyze.sha(build_path), plan_sha256=analyze.sha(campaign / 'plan.json')))

    save_plan(plan)
    with contextlib.redirect_stdout(io.StringIO()):
        report.generate(campaign, base / 'report', plots=False)
    rows = get(base / 'report' / 'summary.json')
    pairs = get(base / 'report' / 'pairwise_summary.json')
    assert len(plan['cases']) == 48
    row = next(r for r in rows if r['updates'] == 0 and r['metric'] == 'writes.native_calls.total_ns')
    assert row['median'] == row['min'] == row['max'] == 0 and row['observations'] == 2
    assert all(not r['complete'] and r['paired_ratio_median'] is None for r in pairs
        if r['updates'] == 0 and r['metric'] == 'writes.native_calls.total_ns')
    row = next(r for r in pairs if r['updates'] == 0 and r['visibility'] == 'single'
        and r['metric'] == 'reads.zero_history_repeat_child.duration_ns'
        and r['numerator'] == 'optimized-offset' and r['denominator'] == 'baseline-offset')
    assert row['complete'] and row['paired_ratio_median'] == .2
    text = (base / 'report' / 'REPORT.md').read_text()
    assert 'Zero-history current-version direct reads' in text and 'Baseline offset' in text
    assert 'Optimized offset' in text and 'Unshortened offset' not in text and 'Shortened offset' not in text
    assert '| Single version | 3 | 0 | N/A | N/A | N/A | N/A | N/A |' in text
    assert 'CPU pin: 7' in text and '2 matched repetitions' in text
    assert 'Scalar repeats after one capability cast' in text
    for filename, digest in get(base / 'report' / 'inputs.json')['generated_sha256'].items():
        assert analyze.sha(base / 'report' / filename) == digest
    print('PASS 48 synthetic records: both visibilities, histories 0/1/8/64, three labels, paired ratios, hashes, N/A zero-update tables')

    # Exercise the real plot arithmetic with an in-memory graphics stub, not a renderer.
    class Axis:
        def __init__(self, col): self.col, self.bars, self.labels = col, [], []
        def bar(self, xs, ys, **kw):
            assert all(math.isfinite(y) for y in ys)
            if self.col == 0: assert all(x > .5 for x in xs), 'zero-update bar plotted'
            self.bars.append((xs, ys))
        def errorbar(self, xs, ys, yerr, **kw): assert all(math.isfinite(x) and x >= 0 for part in yerr for x in part)
        def text(self, x, y, text, **kw): self.labels.append(text)
        def get_xaxis_transform(self): return None
        def __getattr__(self, name):
            if name == 'transAxes': return None
            if name == 'get_legend_handles_labels': return lambda: ([], [])
            return lambda *a, **kw: None
    class Grid:
        def __init__(self): self.axes = {(i, j): Axis(j) for i in range(2) for j in range(2)}
        def __getitem__(self, key): return self.axes[key]
    class Figure:
        def suptitle(self, *a, **kw): pass
        def legend(self, *a, **kw): pass
        def savefig(self, path, **kw):
            if str(path).endswith('.svg'): Path(path).write_text('<svg>MOCK TEST ONLY</svg>')
    grid = Grid()
    pyplot = types.ModuleType('matplotlib.pyplot')
    pyplot.subplots = lambda *a, **kw: (Figure(), grid)
    pyplot.close = lambda *a: None
    matplotlib = types.ModuleType('matplotlib')
    matplotlib.rcParams = {}
    matplotlib.use = lambda *a: None
    matplotlib.pyplot = pyplot
    mapping = {(r['visibility'], r['parents'], r['updates'], r['variant'], r['metric']): r for r in rows}
    groups = sorted({(x['visibility'], x['parents'], x['updates']) for x in plan['cases']})
    with patch.dict(sys.modules, {'matplotlib': matplotlib, 'matplotlib.pyplot': pyplot}):
        report.plot(base / 'report', mapping, groups, plan)
    assert all('N/A' in grid.axes[i, 0].labels for i in range(2))
    print('PASS plot arithmetic with graphics stub: no divide-by-zero, nonfinite bars, or zero-update write bars')

    first = plan['cases'][0]
    folder = campaign / 'cases' / first['id']
    original = get(folder / 'stdout.json')
    def native(value): return compare.validate_native(value, first, campaign / 'stores' / first['id'], 2, 3, 512)
    disabled = copy.deepcopy(original)
    disabled['args']['repeat_reads'] = 0
    for stage in ('reads', 'reopened_reads'):
        disabled[stage]['repeat_in_one_transaction'] = dict(iterations_per_transaction=0,
            expected_checksum=0, alias=None, child=None, child_precast=None)
        disabled[stage]['zero_history_repeat_child'] = None
    compare.validate_native(disabled, first, campaign / 'stores' / first['id'], 2, 0, 512)
    analyze.verify_read_contract(disabled, first, dict(reads=2, repeat_reads=0))
    bad = copy.deepcopy(original)
    bad['writes']['native_calls']['p50_ns'] = 1
    rejects(lambda: native(bad), 'fabricated latency')
    bad = copy.deepcopy(original)
    bad['reads']['zero_history_repeat_child']['duration_ns'] += 1
    rejects(lambda: native(bad), 'actual timed call')
    bad = copy.deepcopy(original)
    bad['reads']['repeat_in_one_transaction']['child_precast']['checksum'] += 1
    rejects(lambda: native(bad), 'precast scalar-repeat checksum')
    bad = copy.deepcopy(original)
    bad['fixture']['read_case'] = 'post-update-alias'
    rejects(lambda: native(bad), 'classification')
    bad = copy.deepcopy(original)
    bad['storage']['update_logical_growth_bytes'] = 1
    rejects(lambda: native(bad), 'logical storage')
    missing = copy.deepcopy(plan)
    missing['cases'].pop()
    save_plan(missing)
    rejects(lambda: analyze.analyze(campaign, base / 'invalid'), 'unmatched three-way')
    save_plan(plan)
    (folder / 'stdout.json').write_text(json.dumps(original) + ' ')
    rejects(lambda: analyze.analyze(campaign, base / 'tampered'), 'stdout hash')
    print('PASS disabled repeat batches and rejection of fabricated zero-write quantile, mismatched control/precast samples, wrong classification, zero-update growth, missing variant, tampered stdout')

print('ALL SYNTHETIC CHECKS PASSED; no native binaries, Cargo, benchmarks, profilers or actual figure renderer executed')
