"""Pure-Python campaign checks: no Cargo, native executables, media or SSH."""
import hashlib
import copy
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import all_components_build as builder
import remote_all_components as runner


def gc_fixture(case, data):
    w = case['workload']
    interleave = w['scheduling'] == 'natural' and case['collector'] != 'reference'
    wanted = 64 if w['mode'] == 'mutating' else 0
    during = wanted if interleave else 0
    live = runner.graph_oracle(w, 0)['node_count'] + 1
    upper = live + (8 if case['profile']['addressing'] == 'offset' and during else 0)
    return dict(schema_version=1, compiled_components=runner.expected_components(case['profile']),
                parameters=dict(collector=case['collector'], shape=w['shape'], nodes_argument=w['nodes'],
                    scheduling=w['scheduling'], mode=w['mode'], trial=case['repetition'], log_blocks=4096,
                    data_dir=str(data), offsets=case['profile']['addressing'] == 'offset',
                    moving_offsets=case['profile']['moving_offsets'],
                    collector_supports_moving_objects=case['profile']['addressing'] == 'table' or case['profile']['moving_offsets'],
                    mvcc=case['profile']['visibility'] == 'mvcc', interleave_transactions=interleave,
                    max_slices=1 if interleave else None),
                transactions=dict(requested_commits=wanted, performed_commits=wanted, commits_argument=64,
                                  during_gc=during, after_gc=wanted-during),
                outputs=dict(before=runner.graph_oracle(w, 0), **{k: runner.graph_oracle(w, wanted)
                    for k in ('after', 'reopened', 'expected_final')}),
                gc=dict(marked_objects=live, graph_live_objects=live, marked_fixture_upper=upper,
                        conservative_marked_excess=0, counters=dict(reclaimed_chunk_entries=0, copied_objects=0,
                        copied_record_bytes=0, durable_batches=1), calls=1, wall_interval_ns=4,
                        api_time_sum_ns=2, max_public_call_ns=2,
                        timing=dict(residuals_valid=True),
                        first_call_details=dict(timing=dict(residuals_valid=True)),
                        peak_call_details=dict(timing=dict(residuals_valid=True)),
                        application_unavailable_windows=dict(max_ns=2, total_ns=2,
                            winning_interval=dict(timing=dict(residuals_valid=True)))),
                reopen=dict(exclusive_precision_check_marked=None), gc_plus_all_transactions_wall_ns=5)


def cc_metrics(policy='current-state-only', workload='read-only', anomalous=False):
    def counts(attempts, committed):
        return dict(attempts=attempts, successful_attempts=committed, committed_operations=committed,
                    conflict_aborts=attempts-committed, retries=attempts-committed, unexpected_errors=0)
    return dict(requested_elapsed_ns=500_000_000, effective_elapsed_ns=500_000_000,
                attempts_per_second=20.0, committed_operations_per_second=16.0, counts=counts(10, 8),
                p50_ns=31, p95_ns=None, p99_ns=None,
                fairness=dict(min_max_ratio=0.5, coefficient_of_variation=0.1),
                gc=dict(barriers=1, total_ns=100, max_pause_ns=50, elapsed_share=2e-7, policy_mode=policy),
                versions=dict(created=0, opportunistically_pruned=0, barrier_pruned=0, resident_after_final_barrier=0),
                schedules_per_second=8.0 if workload == 'write-skew' else None,
                restore=dict(counts=counts(4, 4), p50_ns=31, p95_ns=None, p99_ns=None) if workload == 'write-skew' else None,
                anomalous_conflict=anomalous)


class Contracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.campaign = runner.campaign_plan()
        cls.gc = [c for c in cls.campaign['cases'] if c['suite'] == 'gc']
        cls.moving = [c for c in cls.campaign['cases'] if c['suite'] == 'gc-moving']

    def test_matrix_and_exact_features(self):
        self.assertEqual(len(self.gc), 5040)
        self.assertEqual(len({(c['profile']['id'], c['collector'], c['media']) for c in self.gc}), 168)
        self.assertEqual(len([c for c in self.campaign['cases'] if c['suite'] == 'cc']), 2520)
        self.assertEqual(self.campaign['execution_order'], runner.campaign_plan()['execution_order'])
        jobs = builder.jobs()
        gc_jobs = [j for j in jobs if j['id'].startswith('gc-')]
        self.assertEqual(len(gc_jobs), 42)
        self.assertEqual(len([j for j in gc_jobs if 'moving-offsets' in j['features']]), 14)
        self.assertEqual(len(self.moving), 840)
        self.assertEqual(self.campaign['measured_gc_trials'], 5880)
        self.assertEqual(self.campaign['native_gc_builds'], 42)
        self.assertEqual(len({(c['profile']['id'], c['media']) for c in self.moving}), 28)
        self.assertTrue(all(c['collector'] == 'retained' and c['profile']['moving_offsets'] for c in self.moving))
        self.assertEqual(sum(c['suite'] == 'gc-moving-warmup' for c in self.campaign['cases']), 56)
        self.assertEqual(sum(c['suite'] == 'gc-warmup' for c in self.campaign['cases']), 336)
        moving_gaps = [c for c in self.campaign['cases'] if c['suite'] == 'moving-gap']
        self.assertEqual(len(moving_gaps), 56)
        self.assertTrue(all(c['status'] == 'unsupported' and 'contract' not in c for c in moving_gaps))
        ordered = {c['id']: c for c in self.campaign['cases']}
        first_measurement = next(i for i, identity in enumerate(self.campaign['execution_order'])
                                 if not ordered[identity]['suite'].endswith('-warmup'))
        self.assertEqual(first_measurement, 392)
        self.assertEqual(len([j for j in jobs if j['id'].startswith('cc-')]), 14)
        for job in jobs:
            self.assertIn('--no-default-features', job['command'])
        for job in gc_jobs:
            self.assertEqual(len([f for f in job['features'] if f.startswith('cc-')]), 1)
            if 'moving-offsets' in job['features']:
                self.assertIn('offsets', job['features'])
        self.assertEqual(len([j for j in jobs if j['id'].startswith('probe-')]), 8)
        gaps = [c for c in self.campaign['cases'] if c['suite'] == 'native-gap']
        self.assertTrue(any('native-pmem' in c['id'] for c in gaps))
        self.assertTrue(all(c['status'] == 'unsupported' for c in gaps))

    def test_offset_qualification_selects_nonempty_integration_harness(self):
        cases = self.campaign['cases']
        self.assertEqual(len(cases), 9484)
        self.assertEqual(sum('contract' in c for c in cases), 8832)
        self.assertEqual(sum(c.get('status') == 'unsupported' for c in cases), 644)
        offset_cases = [c for c in cases if c['suite'] == 'offset']
        self.assertEqual(len(offset_cases), 8)
        qualifications = [c for c in offset_cases if c['contract'] == 'tests']
        self.assertEqual(len(qualifications), 4)
        self.assertEqual({c['target'] for c in qualifications}, {'collector'})
        self.assertEqual({(c['job'], c['media']) for c in qualifications}, {
            (f'offset-tests-{addressing}', media)
            for addressing in ('table', 'offset') for media in ('file-nvme', 'file-optane')})
        jobs = [j for j in builder.jobs() if j['id'].startswith('offset-tests-')]
        self.assertEqual(len(jobs), 2)
        for job in jobs:
            command = job['command']
            self.assertNotIn('--tests', command)
            self.assertEqual(command[command.index('--test') + 1], 'collector')

    def test_every_cc_worker_count_uses_the_same_sixteen_cpu_placement(self):
        cc = [c for c in self.campaign['cases'] if c['suite'] == 'cc']
        self.assertEqual({c['workers'] for c in cc}, {1, 2, 4, 8, 16})
        expected = ['numactl', '--physcpubind=0-15', '--membind=0']
        self.assertTrue(all(c['placement'] == expected for c in cc))
        self.assertEqual(self.campaign['suite_placements']['cc'], expected)
        self.assertTrue(all(c['placement'] == ['numactl', '--physcpubind=0-7', '--membind=0']
                            for c in self.campaign['cases'] if c.get('contract') == 'gc'))
        source = (runner.ROOT / 'crates/wasmtime/src/runtime/transaction/config.rs').read_text()
        enum = source.split('pub enum TransactionConcurrencyPolicy {', 1)[1].split('}', 1)[0]
        self.assertEqual(runner.CC_DEBUG['strict-2pl'], 'StrictTwoPhaseLocking')
        for label in runner.CC_DEBUG.values():
            self.assertIn(label + ',', enum)

    def test_observed_affinity_and_numa_are_required(self):
        case = next(c for c in self.campaign['cases'] if c['suite'] == 'cc')
        observed = dict(affinity=list(range(16)), membind_nodes=[0],
                        memory_policy='bind',
                        numactl_show=dict(exit_code=0, stdout='membind: 0\n', stderr=''))
        runner.validate_placement(observed, case)
        for wrong in (dict(observed, affinity=list(range(8))), dict(observed, membind_nodes=[1]),
                      dict(observed, memory_policy='default')):
            with self.assertRaises(ValueError):
                runner.validate_placement(wrong, case)
        with tempfile.TemporaryDirectory() as temporary:
            record = Path(temporary) / 'observed.json'
            with patch.object(runner.os, 'sched_getaffinity', return_value=set(range(16))), \
                 patch.object(runner.subprocess, 'run', return_value=SimpleNamespace(
                     returncode=0, stdout='policy: bind\nmembind: 0 \n', stderr='')), \
                 patch.object(runner.os, 'execv') as execute:
                runner.placed_exec(record, ['/fixture/binary', '--fixture'])
            saved = json.loads(record.read_text())
            self.assertEqual(saved['affinity'], list(range(16)))
            self.assertEqual(saved['membind_nodes'], [0])
            execute.assert_called_once_with('/fixture/binary', ['/fixture/binary', '--fixture'])

    def test_all_gc_workload_oracles(self):
        for case in self.gc + self.moving:
            data = Path('/fixture/owned')
            runner.validate_gc(gc_fixture(case, data), case, data)

    def test_gc_timing_residual_flags_are_required_for_every_scope(self):
        case, data = self.moving[0], Path('/fixture/owned')
        valid = gc_fixture(case, data)
        runner.validate_gc(valid, case, data)
        scopes = (
            ('overall', ('timing',)),
            ('first', ('first_call_details', 'timing')),
            ('peak', ('peak_call_details', 'timing')),
            ('winning', ('application_unavailable_windows', 'winning_interval', 'timing')),
        )
        for scope, path in scopes:
            for invalid in (False, None, 'missing'):
                with self.subTest(scope=scope, invalid=invalid):
                    result = copy.deepcopy(valid)
                    timing = result['gc']
                    for key in path:
                        timing = timing[key]
                    if invalid == 'missing':
                        del timing['residuals_valid']
                    else:
                        timing['residuals_valid'] = invalid
                    with self.assertRaises((ValueError, KeyError)):
                        runner.validate_gc(result, case, data)

    def test_reject_wrong_components_graph_chunk_and_progress(self):
        case, data = self.gc[0], Path('/fixture/owned')
        mutations = [
            lambda r: r['compiled_components'].update(concurrency_control='OptimisticValidation'),
            lambda r: r['outputs']['reopened'].update(root_aliases=0),
            lambda r: r['outputs']['expected_final'].update(scalar=999),
            lambda r: r['gc']['counters'].pop('reclaimed_chunk_entries'),
            lambda r: r['gc']['counters'].update(reclaimed_chunk_entries=-1),
            lambda r: r['gc']['counters'].update(reclaimed_chunk_entries=True),
            lambda r: r['parameters'].update(data_dir='/other/media'),
            lambda r: r['parameters'].pop('moving_offsets'),
            lambda r: r['parameters'].update(collector_supports_moving_objects=False),
            lambda r: r['transactions'].update(during_gc=1, after_gc=0),
            lambda r: r['gc']['application_unavailable_windows'].update(max_ns=0),
        ]
        for mutate in mutations:
            result = gc_fixture(case, data)
            mutate(result)
            with self.assertRaises((ValueError, KeyError)):
                runner.validate_gc(result, case, data)

    def test_moving_capability_flags_and_synchronous_residual_are_checked(self):
        case = next(c for c in self.moving if c['workload']['mode'] == 'mutating')
        data = Path('/fixture/owned')
        for key in ('moving_offsets', 'collector_supports_moving_objects'):
            result = gc_fixture(case, data)
            result['parameters'][key] = False
            with self.assertRaises(ValueError):
                runner.validate_gc(result, case, data)
        # The mover can still close admission synchronously for its selected C.
        result = gc_fixture(case, data)
        result['transactions'].update(during_gc=0, after_gc=64)
        result['gc']['marked_fixture_upper'] = result['gc']['graph_live_objects']
        result['gc'].update(wall_interval_ns=10_000_000_000, api_time_sum_ns=10_000_000_000,
                            max_public_call_ns=10_000_000_000)
        result['gc']['application_unavailable_windows'].update(max_ns=10_000_000_000, total_ns=10_000_000_000)
        result['gc_plus_all_transactions_wall_ns'] = 10_000_000_001
        runner.validate_gc(result, case, data)
        ordinary_offset = next(c for c in self.gc if c['profile']['addressing'] == 'offset')
        result = gc_fixture(ordinary_offset, data)
        result['parameters']['collector_supports_moving_objects'] = True
        with self.assertRaises(ValueError):
            runner.validate_gc(result, ordinary_offset, data)
        invalid_profile = dict(case, profile=dict(case['profile'], features=['cc-lockbased', 'offsets']))
        with self.assertRaises(ValueError):
            runner.validate_gc(gc_fixture(case, data), invalid_profile, data)

    def test_cc_sixteen_workers_pass_and_only_real_unavailability_can_skip(self):
        case = next(c for c in self.campaign['cases'] if c['suite'] == 'cc' and c['workers'] == 16)
        features = ['transaction-cc-' + case['profile']['cc']]
        spec = dict(policy=case['policy'], visibility_mode='single-version', concurrency_control='lockbased',
                    compiled_features=features, backend='vmemory', workload=case['workload'], workers=16,
                    repetition=0, seed=0x5EED5EEDD15CA11E)
        records = [dict(record_type='driver', schema_version=2, compiled_policy=case['policy'],
                        visibility_mode='single-version', concurrency_control='lockbased',
                        compiled_features=features, available_parallelism=8, gc_policy_mode='current-state-only'),
                   dict(record_type='skipped_cell', schema_version=2, spec=spec, reason='16 exceeds 8'),
                   dict(record_type='complete', schema_version=2, policy=case['policy'], completed_cells=0,
                        skipped_cells=1, tfunc_controls=0)]
        self.assertEqual(runner.validate_cc(records, case)[0], 'unsupported')
        records[0]['available_parallelism'] = 16
        with self.assertRaises(ValueError):
            runner.validate_cc(records, case)
        records[1].update(record_type='cell', metrics=cc_metrics(workload=case['workload']))
        records[2].update(completed_cells=1, skipped_cells=0)
        for workers in (1, 2, 4, 8, 16):
            matching = dict(case, workers=workers)
            spec['workers'] = workers
            self.assertEqual(runner.validate_cc(records, matching)[0], 'passed')
        records[0]['compiled_features'] = ['transaction-cc-wound-wait']
        with self.assertRaises(ValueError):
            runner.validate_cc(records, case)

    def test_cc_metrics_reject_empty_invalid_counts_rates_and_policy_but_keep_anomaly(self):
        metrics = cc_metrics()
        runner.validate_cc_metrics(metrics, 'current-state-only', 'read-only')
        for workload in ('read-only', 'disjoint-writes', 'hot-key', 'write-skew'):
            runner.validate_cc_metrics(cc_metrics(workload=workload, anomalous=True), 'current-state-only', workload)
        mutations = [lambda r: r.clear(), lambda r: r.pop('fairness'),
            lambda r: r.update(requested_elapsed_ns=1), lambda r: r.update(effective_elapsed_ns=0),
            lambda r: r.update(attempts_per_second=float('nan')),
            lambda r: r.update(committed_operations_per_second=float('inf')),
            lambda r: r.update(attempts_per_second=-1), lambda r: r.update(attempts_per_second=21),
            lambda r: r['counts'].update(attempts=11), lambda r: r['counts'].update(successful_attempts=7),
            lambda r: r['counts'].update(retries=1), lambda r: r['counts'].update(unexpected_errors=1),
            lambda r: r['counts'].update(conflict_aborts=-1), lambda r: r['counts'].update(attempts=True),
            lambda r: r['gc'].update(policy_mode='mvcc-compliant'),
            lambda r: r['gc'].update(elapsed_share=float('nan')),
            lambda r: r['fairness'].update(coefficient_of_variation=float('inf')),
            lambda r: r['versions'].update(created=-1), lambda r: r.update(p50_ns=-1),
            lambda r: r.update(restore={}), lambda r: r.update(schedules_per_second=float('nan'))]
        for mutate in mutations:
            bad = copy.deepcopy(metrics)
            mutate(bad)
            with self.assertRaises((ValueError, KeyError)):
                runner.validate_cc_metrics(bad, 'current-state-only', 'read-only')
        bad_restore = cc_metrics(workload='write-skew')
        bad_restore['restore']['counts']['unexpected_errors'] = 1
        with self.assertRaises(ValueError):
            runner.validate_cc_metrics(bad_restore, 'current-state-only', 'write-skew')

    def test_empty_harness_and_incomplete_logging_rejected(self):
        with self.assertRaises(ValueError):
            runner.validate_tests('test result: ok. 0 passed; 0 failed; 0 ignored;')
        self.assertEqual(runner.validate_tests('test result: ok. 18 passed; 0 failed; 2 ignored;'), [('18', '2')])
        with self.assertRaises(ValueError):
            runner.validate_logging('phase,logging\ncommit,zero\n')

    def test_standalone_addressing_cannot_be_substituted(self):
        stdout = ('addressing=RewriteAtSafepoint, before=0x100000001, after=0x200000001\n'
                  'copied=2, rewritten_slots=2, resident_object_entries=0\n'
                  'cycle, aliases and retained graph recovered\n')
        runner.validate_offset(stdout, dict(job='offset-offset'))
        with self.assertRaises(ValueError):
            runner.validate_offset(stdout, dict(job='offset-table'))

    def test_frozen_sources_and_qualification_hashes(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            (base / 'Cargo.lock').write_text('frozen')
            files = {'Cargo.lock': builder.digest(base / 'Cargo.lock')}
            identity = dict(files=files, tree_sha256=hashlib.sha256(builder.canonical(files)).hexdigest())
            frozen = dict(wasmtime=identity, wasm_tools=identity)
            builder.verify_sources(frozen, base, base)
            evidence = dict(path='Cargo.lock', sha256=files['Cargo.lock'])
            gate = dict(source_freeze_sha256='source', **{key: dict(status='passed', evidence=[evidence])
                        for key in ('final_gc', 'pmem_debug')})
            builder.save(base / 'gate.json', gate)
            runner.qualification(base / 'gate.json', 'source')
            (base / 'Cargo.lock').write_text('changed')
            with self.assertRaises(ValueError):
                builder.verify_sources(frozen, base, base)
            with self.assertRaises(ValueError):
                runner.qualification(base / 'gate.json', 'source')

    def test_builder_retains_failed_profiles_and_copies_artifacts(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            root, wasm = base / 'src', base / 'wasm-tools-transaction'
            root.mkdir()
            wasm.mkdir()
            sysroot = base / 'toolchain'
            (sysroot / 'bin').mkdir(parents=True)
            (sysroot / 'bin/rustc').write_bytes(b'compiler fixture')
            executable = base / 'cargo-executable'
            executable.write_bytes(b'executable fixture')
            frozen = dict(wasmtime=dict(files={'Cargo.lock': 'fixture'}), wasm_tools=dict(files={'Cargo.lock': 'fixture'}))
            freeze = base / 'freeze.json'
            builder.save(freeze, frozen)
            args = SimpleNamespace(workspace=base / 'build', wasm_tools=wasm, freeze=freeze, jobs=2, rustflags='-C target-cpu=native')
            jobs = [dict(id=name, command=['cargo', 'build'], features=['cc-lockbased'], tests=False, native=True)
                    for name in ('good', 'failed')]
            def fake_run(command, **kwargs):
                if fake_run.calls == 0:
                    artifact = dict(reason='compiler-artifact', profile=dict(test=False),
                                    executable=str(executable), target=dict(name='fixture'))
                    kwargs['stdout'].write((json.dumps(artifact) + '\n').encode())
                fake_run.calls += 1
                return SimpleNamespace(returncode=0 if fake_run.calls == 1 else 1)
            fake_run.calls = 0
            with patch.object(builder, 'ROOT', root), patch.object(builder, 'verify_sources'), \
                 patch.object(builder, 'jobs', return_value=jobs), \
                 patch.object(builder, 'capture', side_effect=lambda cmd, cwd: str(sysroot) if '--print' in cmd else 'fixture version'), \
                 patch.object(builder.subprocess, 'run', side_effect=fake_run):
                self.assertEqual(builder.build(args), 1)
            manifest = json.loads((args.workspace / 'build.json').read_text())
            self.assertTrue(manifest['source_verified_after_build'])
            self.assertEqual(manifest['status'], 'build-failures')
            self.assertEqual([j['status'] for j in manifest['jobs']], ['built', 'failed'])
            artifact = manifest['jobs'][0]['artifacts'][0]
            self.assertEqual(Path(artifact['path']).read_bytes(), b'executable fixture')
            self.assertEqual(artifact['sha256'], builder.digest(executable))


class Ledger(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)
        self.workspace = self.base / 'build'
        self.workspace.mkdir()
        (self.workspace / 'source-freeze.json').write_text('{}')
        self.binary = self.workspace / 'fixture-binary'
        self.binary.write_bytes(b'fixture only, never executed')
        self.campaign = runner.campaign_plan()
        self.case = next(c for c in self.campaign['cases'] if c['suite'] == 'gc')
        build = dict(status='built', source_verified_after_build=True,
                     source_freeze_sha256=builder.digest(self.workspace / 'source-freeze.json'),
                     source_roots=dict(wasmtime=str(self.base / 'src'), wasm_tools=str(self.base / 'tools')),
                     jobs=[dict(id=self.case['job'], status='built', artifacts=[dict(target=self.case['target'],
                               path=str(self.binary), sha256=builder.digest(self.binary))])])
        builder.save(self.workspace / 'build.json', build)
        self.args = SimpleNamespace(workspace=self.workspace, output=self.base / 'results',
            nvme_dir=self.base / 'nvme', optane_dir=self.base / 'optane', qualification=self.base / 'gate.json',
            suites='gc', retry_failed=False, timeout=1)
        self.args.nvme_dir.mkdir()
        self.args.optane_dir.mkdir()
        campaign = dict(cases=[self.case, dict(id='gap', suite='pmem', status='not-yet-run')],
                        execution_order=[self.case['id']])
        mocks = [patch.object(runner, 'campaign_plan', return_value=campaign),
                 patch.object(runner, 'verify_sources'), patch.object(runner, 'qualification', return_value={}),
                 patch.object(runner, 'store_metadata', side_effect=lambda p: dict(path=str(p),
                     device=1 if p == self.args.nvme_dir else 2, devices={'path': '/dev/nvme0n1'},
                     mount=dict(fstype='xfs', options='rw,dax=always'))),
                 patch.object(runner.subprocess, 'check_output', return_value='fixture numa')]
        for mock in mocks:
            mock.start()
            self.addCleanup(mock.stop)

    def fake_execute(self, command, env, stdout, stderr, timeout):
        data = Path(command[command.index('--data-dir') + 1])
        result = gc_fixture(self.case, data)
        stdout.write_text(json.dumps(result))
        stderr.write_bytes(b'raw stderr\xff')
        record = Path(command[command.index('--record') + 1])
        builder.save(record, dict(affinity=list(range(8)), membind_nodes=[0],
                                 memory_policy='bind',
                                 numactl_show=dict(exit_code=0, stdout='membind: 0\n', stderr='')))
        return dict(exit_code=0, timed_out=False, wall_seconds=0.1)

    def test_resume_failure_retry_raw_integrity_and_gaps(self):
        def fail(command, env, stdout, stderr, timeout):
            stdout.write_text('partial failure')
            stderr.write_text('failure evidence')
            return dict(exit_code=9, timed_out=False, wall_seconds=0.1)
        with patch.object(runner, 'execute', side_effect=fail) as execute:
            self.assertEqual(runner.run(self.args), 1)
            self.assertEqual(runner.run(self.args), 1)
            self.assertEqual(execute.call_count, 1)
        self.args.retry_failed = True
        with patch.object(runner, 'execute', side_effect=self.fake_execute) as execute:
            self.assertEqual(runner.run(self.args), 0)
            self.assertEqual(runner.run(self.args), 0)
            self.assertEqual(execute.call_count, 1)
        attempts = runner.attempts_for(self.args.output, self.case)
        self.assertEqual(len(attempts), 2)
        self.assertEqual((attempts[0] / 'main.stdout').read_text(), 'partial failure')
        report = json.loads((self.args.output / 'coverage.json').read_text())
        self.assertFalse(report['complete'])
        self.assertEqual(report['suites']['pmem'], {'not-yet-run': 1})
        self.assertEqual(report['suite_placements']['gc']['observed'],
                         [dict(affinity=list(range(8)), membind_nodes=[0], memory_policy='bind')])
        result_path = attempts[-1] / 'result.json'
        original = result_path.read_text()
        result = json.loads(original)
        result['result']['compiled_components']['visibility'] = 'Mvcc'
        builder.save(result_path, result)
        with self.assertRaises(ValueError):
            runner.run(self.args)
        result_path.write_text(original)
        (attempts[-1] / 'main.stdout').write_text('tampered')
        with self.assertRaises(ValueError):
            runner.run(self.args)

    def test_timeout_preserves_raw_and_interrupt_gets_terminal_failure(self):
        def timeout(command, env, stdout, stderr, limit):
            stdout.write_text('partial timeout')
            stderr.write_text('timeout diagnostic')
            return dict(exit_code=-9, timed_out=True, wall_seconds=limit)
        with patch.object(runner, 'execute', side_effect=timeout):
            self.assertEqual(runner.run(self.args), 1)
        attempt = runner.attempts_for(self.args.output, self.case)[0]
        row = json.loads((attempt / 'result.json').read_text())
        self.assertTrue(row['raw'][0]['timed_out'])
        (attempt / 'result.json').unlink()
        with patch.object(runner, 'execute') as execute:
            self.assertEqual(runner.run(self.args), 1)
            execute.assert_not_called()
        self.assertIn('interrupted', json.loads((attempt / 'result.json').read_text())['error'])

    def test_supported_moving_case_executes_and_resumes(self):
        self.case = next(c for c in self.campaign['cases'] if c['suite'] == 'gc-moving')
        build = json.loads((self.workspace / 'build.json').read_text())
        build['jobs'][0]['id'] = self.case['job']
        builder.save(self.workspace / 'build.json', build)
        self.args.suites = 'gc-moving'
        campaign = dict(cases=[self.case], execution_order=[self.case['id']])
        with patch.object(runner, 'campaign_plan', return_value=campaign), \
             patch.object(runner, 'execute', side_effect=self.fake_execute) as execute:
            self.assertEqual(runner.run(self.args), 0)
            self.assertEqual(runner.run(self.args), 0)
            self.assertEqual(execute.call_count, 1)
        attempt = runner.attempts_for(self.args.output, self.case)[0]
        result = json.loads((attempt / 'result.json').read_text())
        self.assertTrue(result['result']['parameters']['moving_offsets'])
        self.assertTrue(result['result']['parameters']['collector_supports_moving_objects'])
        report = json.loads((self.args.output / 'coverage.json').read_text())
        self.assertEqual(report['suites']['gc-moving'], {'passed': 1})

    def test_cc_sixteen_worker_execution_records_and_rechecks_placement(self):
        case = next(c for c in self.campaign['cases'] if c['suite'] == 'cc' and c['workers'] == 16)
        build = json.loads((self.workspace / 'build.json').read_text())
        build['jobs'][0]['id'] = case['job']
        build['jobs'][0]['artifacts'][0]['target'] = case['target']
        attempt, data = self.base / 'cc-attempt', self.base / 'cc-data'
        attempt.mkdir()
        data.mkdir()
        def execute(command, env, stdout, stderr, timeout):
            self.assertEqual(command[:3], ['numactl', '--physcpubind=0-15', '--membind=0'])
            self.assertIn(runner.CC_TEST, command)
            request = json.loads(Path(env['WASMTIME_TRANSACTION_BENCH_REQUEST']).read_text())
            self.assertEqual(request['workers'], [16])
            cc = runner.CC_NAMES.get(case['profile']['cc'], case['profile']['cc'])
            features = ['transaction-cc-' + case['profile']['cc']]
            spec = dict(policy=case['policy'], visibility_mode=case['profile']['visibility'], concurrency_control=cc,
                        compiled_features=features, backend='vmemory', workload=case['workload'], workers=16,
                        repetition=0, seed=request['seed'])
            records = [dict(record_type='driver', schema_version=2, compiled_policy=case['policy'],
                            visibility_mode=spec['visibility_mode'], concurrency_control=cc,
                            compiled_features=features, available_parallelism=16, gc_policy_mode='current-state-only'),
                       dict(record_type='cell', schema_version=2, spec=spec,
                            metrics=cc_metrics(workload=case['workload'], anomalous=True)),
                       dict(record_type='complete', schema_version=2, policy=case['policy'],
                            completed_cells=1, skipped_cells=0, tfunc_controls=0)]
            Path(env['WASMTIME_TRANSACTION_BENCH_OUTPUT']).write_text(''.join(json.dumps(r) + '\n' for r in records))
            stdout.write_text('test result: ok. 1 passed; 0 failed; 0 ignored;')
            stderr.write_text('')
            builder.save(Path(command[command.index('--record') + 1]), dict(
                affinity=list(range(16)), membind_nodes=[0], memory_policy='bind',
                numactl_show=dict(exit_code=0, stdout='policy: bind\nmembind: 0\n', stderr='')))
            return dict(exit_code=0, timed_out=False, wall_seconds=0.1)
        with patch.object(runner, 'execute', side_effect=execute):
            result = runner.run_case(case, build, attempt, data, 1)
        self.assertEqual(result['status'], 'passed')
        self.assertEqual(result['placement'], case['placement'])
        self.assertEqual(result['report_flags'], ['anomalous_conflict'])
        runner.verify_terminal(result, case, build)
        original_stdout = (attempt / 'main.stdout').read_text()
        (attempt / 'main.stdout').write_text('test result: ok. 0 passed; 0 failed; 0 ignored;')
        result['raw'][0]['stdout']['sha256'] = builder.digest(attempt / 'main.stdout')
        with self.assertRaises(ValueError):
            runner.verify_terminal(result, case, build)
        (attempt / 'main.stdout').write_text(original_stdout)
        result['raw'][0]['stdout']['sha256'] = builder.digest(attempt / 'main.stdout')
        result['raw'][0]['placement']['observed']['affinity'] = list(range(8))
        with self.assertRaises(ValueError):
            runner.verify_terminal(result, case, build)


if __name__ == '__main__':
    unittest.main()
