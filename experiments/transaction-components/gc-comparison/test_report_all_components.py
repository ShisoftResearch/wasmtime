"""Pure Python evidence tests. No native commands, Cargo, SSH or benchmarks."""
import copy
import csv
import io
import itertools
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import remote_all_components as runner
import report_all_components as report
from test_remote_all_components import gc_fixture, cc_metrics

UUID = '3c9eeb99-3f24-46f3-b5ef-9bb69d7315f0'


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, sort_keys=True) + '\n')
    return dict(path=str(path), sha256=report.sha(path.read_bytes()))


def gc_result(case, data, ns=100, during=0):
    r = gc_fixture(case, data)
    wanted = r['transactions']['performed_commits']
    r['transactions'].update(during_gc=during, after_gc=wanted-during, all=dict(p50_ns=None, p99_ns=None))
    r['parameters'].update(metadata_cache_bytes=None, metadata_work=16384, slices_per_batch=8,
        slice_bytes=65536 if case['workload']['scheduling'] == 'full' else 4096,
        slice_work=1024 if case['workload']['scheduling'] == 'full' else 128,
        setup_garbage_allocations=8, setup_root_rewrites=8)
    r['gc'].update(wall_interval_ns=4*ns+10, api_time_sum_ns=ns, first_public_call_ns=ns//4,
        max_public_call_ns=ns//2, calls=2)
    r['gc']['application_unavailable_windows'].update(max_ns=2*ns, total_ns=3*ns, count=1)
    r['gc']['marked_fixture_upper'] = r['gc']['graph_live_objects'] + (
        8 if r['parameters']['offsets'] and r['parameters']['interleave_transactions'] and during else 0)
    r['gc_plus_all_transactions_wall_ns'] = 10*ns
    r['reopen']['combined_ns'] = 5*ns
    return r


class Ledger:
    def __init__(self, root, cases, full_plan):
        self.root, self.cases = root, cases
        self.directory = root / 'campaign'; self.directory.mkdir()
        self.build_path, self.freeze_path = root / 'build.json', root / 'source-freeze.json'
        self.plan = dict(schema_version=1, cases=copy.deepcopy(cases), execution_order=[c['id'] for c in cases],
            native_gc_profiles=copy.deepcopy(full_plan['native_gc_profiles']), unavailable_counters=['physical media traffic'])
        self.build = dict(schema_version=1, status='built', source_verified_after_build=True, jobs=[],
            compiler=dict(path='/fixture/compiler', sha256='1'*64), rustc='fixture compiler', source_roots={})
        for c in cases:
            if 'contract' not in c or any(j['id'] == c['job'] for j in self.build['jobs']): continue
            binary = root / 'bin' / c['job']; binary.parent.mkdir(exist_ok=True)
            binary.write_bytes(('fixture executable ' + c['job']).encode())
            self.build['jobs'].append(dict(id=c['job'], status='built', artifacts=[dict(target=c['target'],
                path=str(binary), sha256=report.sha(binary.read_bytes()))]))
        source = dict(revision='a'*40, files={'Cargo.lock':'0'*64})
        source['tree_sha256'] = report.sha(report.canonical(source['files']))
        self.frozen = dict(wasmtime=source, wasm_tools=dict(source, revision='b'*40))
        save(self.freeze_path, self.frozen)
        self.build['source_freeze_sha256'] = report.sha(self.freeze_path.read_bytes()); save(self.build_path, self.build)
        proof = save(root / 'qualification.log', dict(fixture='passed'))
        self.identity = dict(campaign_sha256=report.sha(report.canonical(self.plan)),
            build_sha256=report.sha(self.build_path.read_bytes()), source_freeze_sha256=self.build['source_freeze_sha256'],
            runner_sha256=report.sha((report.HERE / 'remote_all_components.py').read_bytes()),
            helper_sha256=report.sha((report.HERE / 'all_components_build.py').read_bytes()), host='fixture-optane',
            stores={'file-optane': {'mount': {'uuid':UUID, 'fstype':'xfs', 'options':'rw,dax=always'}}},
            qualification=dict(source_freeze_sha256=self.build['source_freeze_sha256'],
                final_gc=dict(status='passed', evidence=[proof]), pmem_debug=dict(status='passed', evidence=[proof])))
        save(self.directory / 'planned-cases.json', self.plan); save(self.directory / 'identity.json', self.identity)
        save(self.directory / 'host.json', dict(platform='fixture OS', cpuinfo='fixture CPU clwb', numa='fixture NUMA'))

    def attempt(self, case, number, status='passed', result=None, anomaly=False):
        d = self.directory / 'attempts' / case['id'] / f'{number:06d}'; d.mkdir(parents=True)
        if status == 'interrupted': save(d / 'started.json', dict(case_id=case['id'])); return d
        r = dict(case_id=case['id'], status=status, binary=report.job_artifact(self.build, case),
            placement=case['placement'], raw=[], environment=dict(TMPDIR=str(d / 'data' / 'tmp')), commands=[])
        if status == 'failed': r['error'] = 'fixture native failure'; save(d / 'result.json', r); return d
        observed = dict(affinity=list(range(16 if case['suite'] == 'cc' else 8)), membind_nodes=[0],
            memory_policy='bind', numactl_show=dict(exit_code=0, stdout='membind: 0\n', stderr=''))
        def raw(label, text):
            out, err = d / (label + '.stdout'), d / (label + '.stderr')
            out.write_text(text); err.write_bytes(b'raw stderr\xff')
            placement = save(d / (label + '.placement.json'), observed); placement['observed'] = observed
            r['raw'].append(dict(label=label, exit_code=0, timed_out=False, wall_seconds=.25,
                stdout=dict(path=str(out), sha256=report.sha(out.read_bytes())),
                stderr=dict(path=str(err), sha256=report.sha(err.read_bytes())), placement=placement))
        contract = case['contract']
        if contract == 'gc':
            result = result or gc_result(case, Path(r['environment']['TMPDIR']).parent)
            raw('main', json.dumps(result)); r['result'] = result
        elif contract == 'cc':
            raw('main', 'test result: ok. 1 passed; 0 failed; 0 ignored;')
            cc = runner.CC_NAMES.get(case['profile']['cc'], case['profile']['cc'])
            features = ['transaction-cc-' + case['profile']['cc']] + (['transaction-mvcc'] if case['profile']['visibility'] == 'mvcc' else [])
            spec = dict(policy=case['policy'], visibility_mode=case['profile']['visibility'], concurrency_control=cc,
                compiled_features=features, backend='vmemory' if case['media'] == 'volatile' else 'file-backed',
                workload=case['workload'], workers=case['workers'], repetition=0, seed=0x5EED5EEDD15CA11E)
            policy = 'mvcc-compliant' if case['profile']['visibility'] == 'mvcc' else 'current-state-only'
            records = [dict(record_type='driver', schema_version=2, compiled_policy=case['policy'],
                visibility_mode=spec['visibility_mode'], concurrency_control=cc, compiled_features=features,
                available_parallelism=16 if status == 'passed' else 1, gc_policy_mode=policy),
                dict(record_type='cell' if status == 'passed' else 'skipped_cell', schema_version=2, spec=spec),
                dict(record_type='complete', schema_version=2, policy=case['policy'], completed_cells=int(status == 'passed'),
                    skipped_cells=int(status != 'passed'), tfunc_controls=0)]
            if status == 'passed': records[1]['metrics'] = cc_metrics(policy=policy, workload=case['workload'], anomalous=anomaly)
            else: records[1]['reason'] = 'fixture actual availability one worker'
            path = d / 'driver.jsonl'; path.write_text(''.join(json.dumps(v) + '\n' for v in records))
            r['driver_jsonl'] = dict(path=str(path), sha256=report.sha(path.read_bytes())); r['result'] = records
        elif contract == 'logging':
            stream = io.StringIO(); writer = csv.DictWriter(stream, fieldnames=['phase','logging','object_table','operations','elapsed_ns','resident_entries'])
            writer.writeheader()
            for phase, policy in itertools.product(('commit','lookup','abort'), ('zero','redo','undo')):
                writer.writerow(dict(phase=phase, logging=policy, object_table='indexed',
                    operations={'commit':8,'lookup':100,'abort':1}[phase], elapsed_ns=100, resident_entries=2))
            raw('main', stream.getvalue()); r['result'] = runner.validate_logging(stream.getvalue())
            for policy in ('zero','redo','undo'): raw('recovery-' + policy, 'object-table=indexed values=[92, 208]\n')
        elif contract == 'offset':
            text = ('addressing=RewriteAtSafepoint, before=0x100000001, after=0x200000001\n'
                'copied=2, rewritten_slots=2, resident_object_entries=0\ncycle, aliases and retained graph recovered\n')
            raw('main', text); r['result'] = runner.validate_offset(text, case)
        else:
            raw('main', 'test result: ok. 4 passed; 0 failed; 1 ignored;'); r['test_counts'] = [['4','1']]
        save(d / 'result.json', r); return d

    def generate(self, name='report', **kw):
        return report.generate(self.directory, self.build_path, self.freeze_path, self.root / name, report.Evidence(), **kw)


class Reports(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.plan = runner.campaign_plan()
        cls.template = next(c for c in cls.plan['cases'] if c['suite'] == 'gc' and c['collector'] == 'retained'
            and c['profile']['cc'] == 'lockbased' and c['profile']['addressing'] == 'table'
            and c['profile']['visibility'] == 'single-version' and c['media'] == 'file-optane'
            and c['workload'] == dict(shape='alias', nodes=4096, scheduling='natural', mode='mutating') and c['repetition'] == 1)
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.root = Path(t.name)
    def cases(self, template=None):
        return [dict(copy.deepcopy(template or self.template), id='fixture-r'+str(r), repetition=r) for r in (1,2,3)]

    def test_latest_failure_or_interruption_never_resurrect_older_pass(self):
        cases = self.cases(); l = Ledger(self.root, cases, self.plan)
        l.attempt(cases[0],1); l.attempt(cases[0],2,'failed')
        l.attempt(cases[1],1); l.attempt(cases[1],2,'interrupted')
        l.attempt(cases[2],1); l.attempt(cases[2],2)
        r = l.generate()
        self.assertEqual([v['repetition'] for v in r['tables']['gc']], [3])
        self.assertEqual([v['latest_status'] for v in r['coverage'][:2]], ['failed','interrupted'])
        self.assertEqual(sum(v['verified'] for v in r['attempts']), 4)
        self.assertEqual(sum(v['selected'] for v in r['attempts']), 1)
        self.assertFalse(r['tables']['gc_summary'][0]['complete_three_repetitions'])

    def test_tampered_latest_raw_and_missing_binary_are_rejected_not_fallback(self):
        cases = self.cases(); l = Ledger(self.root,cases,self.plan)
        l.attempt(cases[0],1); d = l.attempt(cases[0],2); (d/'main.stdout').write_text('{}')
        r = l.generate(); self.assertEqual(r['tables']['gc'], [])
        self.assertEqual(r['coverage'][0]['rejected_attempts'], 1)
        self.assertEqual(r['coverage'][0]['latest_status'], 'evidence-rejected')
        Path(report.job_artifact(l.build,cases[0])['path']).unlink()
        r = l.generate('missing-binary'); self.assertEqual(r['tables']['gc'], [])
        self.assertTrue(any('binary unavailable' in a['error'] for a in r['attempts']))

    def test_three_rep_gc_metrics_varying_work_and_null_not_imputed_zero(self):
        cases = self.cases(); l = Ledger(self.root,cases,self.plan)
        for c, ns, during in zip(cases,[300,100,200],[64,0,16]):
            data = l.directory/'attempts'/c['id']/'000001'/'data'
            l.attempt(c,1,result=gc_result(c,data,ns,during))
        r=l.generate(); v=r['tables']['gc_summary'][0]
        self.assertTrue(v['complete_three_repetitions'])
        self.assertEqual(v['gc_plus_all_transactions_wall_ns.median'],2000)
        self.assertEqual(v['gc.max_public_call_ns.median'],100)
        self.assertEqual(v['gc.application_unavailable_windows.max_ns.median'],400)
        self.assertEqual((v['transactions.during_gc.min'],v['transactions.during_gc.max']),(0,64))
        self.assertEqual(v['transactions.all.p50_ns.n'],0); self.assertIsNone(v['transactions.all.p50_ns.median'])
        with (self.root/'report'/'gc.csv').open() as f: rows=list(csv.DictReader(f))
        self.assertEqual(rows[0]['transactions.all.p50_ns'],'')
        self.assertIn('compiled_components.concurrency_control',rows[0])

    def test_both_warmups_excluded_fourteen_moving_profiles_and_actual_zero_copy(self):
        cases=[copy.deepcopy(next(c for c in self.plan['cases'] if c['suite']==suite)) for suite in ('gc-warmup','gc-moving-warmup','gc-moving')]
        l=Ledger(self.root,cases,self.plan)
        for c in cases:l.attempt(c,1)
        r=l.generate();self.assertEqual(len(r['tables']['gc']),1);self.assertEqual(len(r['moving']),14)
        self.assertEqual([v['copied_objects_sum'] for v in r['moving'] if v['measured_trials']],[0])
        self.assertTrue(all(v['copied_objects_sum'] is None for v in r['moving'] if not v['measured_trials']))
        self.assertEqual(sum(c['warmup'] for c in r['coverage']),2)

    def test_cc_anomaly_retained_and_unsupported_not_zero_throughput(self):
        c=next(c for c in self.plan['cases'] if c['suite']=='cc' and c['profile']['cc']=='lockbased'
            and c['profile']['visibility']=='single-version' and c['workers']==16 and c['workload']=='read-only')
        cases=self.cases(c);l=Ledger(self.root,cases,self.plan);l.attempt(cases[0],1,anomaly=True);l.attempt(cases[1],1,'unsupported')
        r=l.generate();self.assertEqual(len(r['tables']['cc']),1)
        self.assertIs(r['tables']['cc'][0]['metrics.anomalous_conflict'],True)
        self.assertEqual(r['tables']['cc'][0]['metrics.counts.conflict_aborts'],2)
        self.assertEqual(r['coverage'][1]['latest_status'],'unsupported')
        self.assertEqual(r['tables']['cc_summary'][0]['metrics.p99_ns.n'],0)

    def test_logging_nine_rows_per_run_two_record_oracle_and_process_recovery(self):
        c=next(c for c in self.plan['cases'] if c['suite']=='logging' and c['contract']=='logging')
        cases=self.cases(c);l=Ledger(self.root,cases,self.plan)
        for c in cases:l.attempt(c,1)
        r=l.generate();self.assertEqual(len(r['tables']['logging']),27);self.assertEqual(len(r['tables']['logging_recovery']),9)
        self.assertTrue(all(v['complete_three_repetitions'] for v in r['tables']['logging_summary']))
        md=(self.root/'report'/'REPORT.md').read_text();self.assertIn('fixed two-record fixture',md);self.assertIn('not internal recovery latency',md)

    def test_qualifications_gaps_not_run_and_unplanned_attempts_visible(self):
        c=next(c for c in self.plan['cases'] if c['suite']=='offset' and c['contract']=='offset' and c['job']=='offset-offset')
        q=next(c for c in self.plan['cases'] if c['suite']=='probes');gap=copy.deepcopy(next(c for c in self.plan['cases'] if c['suite']=='native-gap'))
        l=Ledger(self.root,[c,q,gap,dict(id='pmem-pending',suite='pmem',status='not-yet-run',reasons=['separate CLWB'])],self.plan)
        l.attempt(c,1);l.attempt(q,1);(l.directory/'attempts'/'unplanned').mkdir()
        r=l.generate();self.assertEqual(len(r['coverage']),4);self.assertEqual(len(r['tables']['qualification']),2)
        self.assertTrue(any('unplanned attempt' in p for p in r['problems']))
        self.assertIn('not the native RequireDaxPmem backend',(self.root/'report'/'REPORT.md').read_text())

    def test_path_mapping_and_rehash_cache_detect_changed_binary(self):
        p=self.root/'archive'/'binary';p.parent.mkdir();p.write_bytes(b'first')
        e=report.Evidence([('/remote/bin',p.parent)]);ref=dict(path='/remote/bin/binary',sha256=report.sha(b'first'))
        self.assertEqual(e.binary(ref,self.root),'rehashed');p.write_bytes(b'second')
        with self.assertRaisesRegex(ValueError,'hash mismatch'):e.binary(ref,self.root)

    def test_manifest_binding_and_output_immutable(self):
        l=Ledger(self.root,self.cases(),self.plan);l.generate()
        with self.assertRaisesRegex(ValueError,'overwrite'):l.generate()
        l.identity['source_freeze_sha256']='f'*64;save(l.directory/'identity.json',l.identity)
        with self.assertRaisesRegex(ValueError,'freeze'):l.generate('other')
        self.assertFalse((self.root/'other').exists())

    def test_no_native_or_remote_command_is_executed(self):
        cases=self.cases();l=Ledger(self.root,cases,self.plan);l.attempt(cases[0],1)
        with patch.object(runner.subprocess,'run',side_effect=AssertionError('native forbidden')),patch.object(runner.subprocess,'check_output',side_effect=AssertionError('native forbidden')):
            l.generate()

    def baseline(self,cases):
        root=self.root/'baseline';d=root/'matrix';d.mkdir(parents=True);binary=self.root/'baseline-bin';binary.write_bytes(b'old binary')
        inputs=dict(runtime_commit='8795edc61a',driver_files={'src/main.rs':'e'*64});save(root/'inputs.json',inputs)
        save(d/'metadata.json',dict(phase='matrix',runtime_commit='8795edc61a',log_blocks=4096,driver_source_sha256='e'*64,
            binaries={'table':report.sha(binary.read_bytes())},mount=dict(exit_code=0,stdout='xfs rw,dax=always '+UUID)))
        plans=[];results=[]
        for i,c in enumerate(cases):
            w=c['workload'];plans.append(['table',w['shape'],w['nodes'],w['scheduling'],w['mode'],c['collector'],c['repetition']])
            v=gc_result(c,d,400);v.pop('compiled_components');v['parameters'].pop('moving_offsets');v['parameters'].pop('collector_supports_moving_objects')
            stem=f"{i:04d}-table-{w['shape']}-{w['nodes']}-{w['mode']}-{c['collector']}-t{c['repetition']}";out=d/(stem+'.stdout');err=d/(stem+'.stderr')
            out.write_text(json.dumps(v));err.write_text('')
            results.append(dict(index=i,exit_code=0,result=v,command=['numactl','--physcpubind=0-7','--membind=0',str(binary)],stdout_sha256=report.sha(out.read_bytes()),stderr_sha256=report.sha(err.read_bytes())))
        save(d/'planned-cases.json',plans);save(d/'results.json',results)
        save(root/'warmup'/'results.json',results);save(root/'calibrate'/'results.json',results)
        return root,root/'inputs.json'

    def test_baseline_matches_only_exact_backend_cells_and_known_revision(self):
        cases=self.cases();extra=dict(copy.deepcopy(cases[0]),id='nvme',media='file-nvme');l=Ledger(self.root,cases+[extra],self.plan)
        for c in l.cases:l.attempt(c,1)
        baseline,inputs=self.baseline(cases);r=l.generate(baseline=baseline,baseline_inputs=inputs)
        matched=[v for v in r['comparisons'] if v['status']=='matched'];self.assertEqual(len(matched),1);self.assertEqual(matched[0]['media'],'file-optane')
        self.assertEqual(matched[0]['baseline_samples'],3)
        l.identity['stores']['file-optane']['mount']['uuid']='other';save(l.directory/'identity.json',l.identity)
        r=l.generate('wrong-media',baseline=baseline,baseline_inputs=inputs);self.assertEqual(r['comparisons'][0]['status'],'not-comparable')
        meta=report.read_json(baseline/'matrix'/'metadata.json');meta['runtime_commit']='c'*40;save(baseline/'matrix'/'metadata.json',meta)
        r=l.generate('wrong-revision',baseline=baseline,baseline_inputs=inputs);self.assertEqual(r['comparisons'],[])
        self.assertTrue(any('revision mismatch' in p for p in r['problems']))

    def test_partial_repetitions_and_changed_recipe_are_not_baseline_comparisons(self):
        cases=self.cases();l=Ledger(self.root,cases,self.plan);l.attempt(cases[0],1);baseline,inputs=self.baseline(cases)
        r=l.generate(baseline=baseline,baseline_inputs=inputs);self.assertEqual(r['comparisons'][0]['status'],'not-comparable')
        for c in cases[1:]:l.attempt(c,1)
        path=l.directory/'attempts'/cases[0]['id']/'000001'/'result.json';row=report.read_json(path)
        row['result']['parameters']['slice_work']=999;out=Path(row['raw'][0]['stdout']['path']);out.write_text(json.dumps(row['result']));row['raw'][0]['stdout']['sha256']=report.sha(out.read_bytes());save(path,row)
        r=l.generate('changed-recipe',baseline=baseline,baseline_inputs=inputs)
        self.assertEqual(r['comparisons'][0]['status'],'not-comparable');self.assertIn('recipe differs',r['comparisons'][0]['reason'])


if __name__=='__main__':unittest.main()
