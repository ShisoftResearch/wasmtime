"""Offline contract checks; no Cargo, native executables, devices, or SSH."""
import copy
import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import all_components_build as builder
import remote_pmem_final as runner


def good(case):
    text = f'running 1 test\ntest {case["test"]} ... ok\n'
    if case['test'] == runner.HARDWARE[0]:
        text += 'dax_pmem_flush_boundary_witness mode=RequireDaxPmem flush_kind=X86Clwb reopened_exact_bytes=true\n'
    if case['stress']:
        target = {'256MiB': 256, '4GiB': 4096}[case['stress']]
        text += f'dax-stress root[0] target={target}MiB objects=99 recovered=99 linear_samples=4 object_samples=9 linear_segments=1\n'
    return text + 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 99 filtered out; finished in 0.1s\n'


class Contracts(unittest.TestCase):
    def test_exact_recipe_inventory_and_ignore_status(self):
        self.assertEqual(len(runner.cases()), 13)
        self.assertEqual(len({x['id'] for x in runner.cases()}), 13)
        all_tests = '\n'.join(x + ': test' for x in runner.REQUIRED)
        ignored = '\n'.join(x + ': test' for x in (*runner.HARDWARE, runner.STRESS))
        self.assertEqual(len(runner.validate_inventory(all_tests, ignored)['required']), 8)
        for a, b in [(all_tests.replace(runner.STRESS, 'missing'), ignored),
                     (all_tests + '\n' + runner.HARDWARE[0] + ': test', ignored),
                     (all_tests, ignored + '\n' + runner.REGRESSIONS[0] + ': test')]:
            with self.assertRaises(ValueError): runner.validate_inventory(a, b)

    def test_no_softskip_zero_test_wrong_mode_or_bad_samples(self):
        for case in runner.cases():
            text = good(case)
            runner.validate_result(case, 0, text, '')
            for bad in [text.replace('running 1 test', 'running 0 tests'), text.replace('0 ignored', '1 ignored'),
                        text + 'set WASMTIME_TEST_REAL_PMEM=1 to run this test\n', text.replace(case['test'], 'wrong_test')]:
                with self.assertRaises(ValueError): runner.validate_result(case, 0, bad, '')
            with self.assertRaises(ValueError): runner.validate_result(case, 1, text, '')
        with self.assertRaises(ValueError): runner.validate_result(runner.cases()[2], 0, good(runner.cases()[2]).replace('X86Clwb', 'Msync'), '')
        case = runner.cases()[-1]
        for before, after in [('recovered=99', 'recovered=98'), ('linear_samples=4', 'linear_samples=0'),
                              ('object_samples=9', 'object_samples=0'), ('target=4096MiB', 'target=256MiB')]:
            with self.assertRaises(ValueError): runner.validate_result(case, 0, good(case).replace(before, after), '')

    def test_environment_cannot_inherit_conflicting_stress_config(self):
        inherited = dict(WASMTIME_TEST_REAL_PMEM='0', WASMTIME_DAX_STRESS_DIRS='/other', WASMTIME_DAX_STRESS_BYTES='1', WASMTIME_TRANSACTION_BENCH_REQUEST='bad')
        value = runner.environment(runner.cases()[0], Path('/owned/case'), inherited)
        self.assertEqual(value['WASMTIME_TEST_REAL_PMEM'], '1')
        self.assertNotIn('WASMTIME_DAX_STRESS_DIRS', value)
        self.assertNotIn('WASMTIME_DAX_STRESS_BYTES', value)
        self.assertNotIn('WASMTIME_TRANSACTION_BENCH_REQUEST', value)
        value = runner.environment(runner.cases()[-1], Path('/owned/case'), inherited)
        self.assertEqual(value['WASMTIME_DAX_STRESS_BYTES'], '4GiB')
        self.assertEqual(value['WASMTIME_DAX_STRESS_OBJECT_ONLY'], '0')

    def test_mapping_witness_accepts_bare_and_exact_inline_libtest_prefix(self):
        case = runner.cases()[2]
        bare = good(case)
        witness = next(line for line in bare.splitlines() if line.startswith('dax_pmem_flush_boundary_witness '))
        inline = bare.replace('test ' + case['test'] + ' ... ok\n' + witness + '\n',
                              'test ' + case['test'] + ' ... ' + witness + '\nok\n')
        for output in (bare, inline):
            with self.subTest(output=output):
                self.assertEqual(runner.validate_result(case, 0, output, '')['mapping_witness'], witness)

    def test_mapping_witness_rejects_wrong_prefix_duplicates_and_bad_oracles(self):
        case = runner.cases()[2]
        bare = good(case)
        marker = 'dax_pmem_flush_boundary_witness '
        witness = next(line for line in bare.splitlines() if line.startswith(marker))
        prefix = 'test ' + case['test'] + ' ... '
        inline = bare.replace(prefix + 'ok\n' + witness + '\n', prefix + witness + '\nok\n')
        invalid = {
            'wrong test prefix': bare.replace(witness, 'test ' + runner.HARDWARE[1] + ' ... ' + witness),
            'arbitrary prefix': bare.replace(witness, 'unexpected ' + witness),
            'repeated inline prefix': inline.replace(prefix + witness, prefix + prefix + witness),
            'missing witness': bare.replace(witness + '\n', ''),
            'two witness lines': inline + witness + '\n',
            'two markers on one line': inline.replace(witness, witness + ' ' + witness),
            'wrong mapping mode': inline.replace('RequireDaxPmem', 'FileBackedMemory'),
            'wrong flush mode': inline.replace('X86Clwb', 'Msync'),
            'reopen mismatch': inline.replace('reopened_exact_bytes=true', 'reopened_exact_bytes=false'),
        }
        for label, output in invalid.items():
            with self.subTest(label=label):
                with self.assertRaises(ValueError): runner.validate_result(case, 0, output, '')

    def test_actual_placement_is_mandatory(self):
        value = dict(affinity=list(range(8)), membind_nodes=[0], memory_policy='bind', numactl_show=dict(exit_code=0))
        runner.validate_placement(value)
        for key, bad in [('affinity', [0]), ('membind_nodes', [1]), ('memory_policy', 'default')]:
            with self.assertRaises(ValueError): runner.validate_placement(dict(value, **{key: bad}))


class FinalBuild(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(); self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name); self.workspace = self.base/'build'; self.workspace.mkdir()
        root, tools = self.base/'src', self.base/'tools'; root.mkdir(); tools.mkdir(); self.root = root
        (root/'scripts').mkdir(); (root/'scripts/transaction-cc-bench.py').write_text("BASE_FEATURES = ('runtime', 'std')\n")
        (root/'Cargo.lock').write_text('lock'); (tools/'Cargo.lock').write_text('lock')
        frozen = dict(schema_version=1)
        for label, directory in [('wasmtime', root), ('wasm_tools', tools)]:
            files = {str(p.relative_to(directory)): builder.digest(p) for p in directory.rglob('*') if p.is_file()}
            frozen[label] = dict(files=files, links={}, tree_sha256=hashlib.sha256(builder.canonical(files)).hexdigest())
        builder.save(self.workspace/'source-freeze.json', frozen)
        (self.workspace/'bin').mkdir(); (self.workspace/'logs').mkdir()
        self.binary = self.workspace/'bin/cc-lockbased--wasmtime'; self.binary.write_bytes(b'never executed')
        self.compiler = self.base/'rustc'; self.compiler.write_bytes(b'never executed')
        log = self.workspace/'logs/cc-lockbased.stdout'; log.write_text('build log')
        features = ['runtime', 'std', 'transaction-cc-lockbased']
        self.build = dict(schema_version=1, status='built', source_verified_after_build=True,
            source_freeze_sha256=builder.digest(self.workspace/'source-freeze.json'), source_roots=dict(wasmtime=str(root), wasm_tools=str(tools)),
            rustc='fixture version', compiler=dict(path=str(self.compiler), sha256=builder.digest(self.compiler)),
            lockfiles={k: {'Cargo.lock': frozen[k]['files']['Cargo.lock']} for k in ('wasmtime', 'wasm_tools')},
            cargo_configuration_hashes={}, environment={}, inherited_build_environment={},
            jobs=[dict(id='cc-lockbased', tests=True, native=True, status='built', exit_code=0, features=features,
              command=['cargo','test','--release','--locked','--lib','--no-run','--no-default-features','--features',','.join(features)],
              logs={log.name: builder.digest(log)}, artifacts=[dict(target='wasmtime',path=str(self.binary),sha256=builder.digest(self.binary))])])
        self.save()

    def save(self): builder.save(self.workspace/'build.json', self.build)

    def test_only_exact_frozen_artifact_is_selected(self):
        self.assertEqual(runner.verify_build(self.workspace)['binary'], self.binary)
        original = copy.deepcopy(self.build)
        for mutate in [lambda b: b.update(jobs=[]), lambda b: b['jobs'].append(copy.deepcopy(b['jobs'][0])),
                       lambda b: b['jobs'][0].update(features=['runtime']), lambda b: b['jobs'][0].update(status='failed'),
                       lambda b: b['jobs'][0]['artifacts'][0].update(target='wrong'), lambda b: b.update(source_verified_after_build=False)]:
            self.build = copy.deepcopy(original); mutate(self.build); self.save()
            with self.assertRaises(ValueError): runner.verify_build(self.workspace)

    def test_source_binary_compiler_log_mutations_rejected(self):
        for path in [self.binary, self.compiler, self.root/'Cargo.lock', self.workspace/'logs/cc-lockbased.stdout']:
            before = path.read_bytes(); path.write_bytes(before+b'changed')
            with self.assertRaises(ValueError): runner.verify_build(self.workspace)
            path.write_bytes(before)

    def test_execution_off_by_default_and_source_outputs_rejected(self):
        args = SimpleNamespace(execute=False, workspace=self.workspace, output=self.base/'out', timeout=1)
        with self.assertRaises(ValueError): runner.run(args)
        self.assertFalse(args.output.exists())
        args.execute = True; args.output = self.root/'out'
        with self.assertRaises(ValueError): runner.run(args)
        self.assertFalse(args.output.exists())

    def test_preflight_failure_keeps_all_cases_and_completion(self):
        args = SimpleNamespace(execute=True,workspace=self.workspace,output=self.base/'out',timeout=1)
        self.binary.write_bytes(b'changed')
        self.assertEqual(runner.run(args),1)
        value = json.loads((args.output/'metadata.json').read_text())
        self.assertIn('completed_utc',value); self.assertEqual(value['not_run_cases'],13)
        self.assertEqual(len(json.loads((args.output/'results.json').read_text())),13)

    def test_all_cases_attempted_after_test_failure_with_no_native_execution(self):
        args=SimpleNamespace(execute=True,workspace=self.workspace,output=self.base/'out',pmem_dir=self.base/'pmem',timeout=1); args.pmem_dir.mkdir()
        def fake(command, output, env, timeout, cwd):
            if output.name=='mount': text=json.dumps(dict(filesystems=[dict(fstype='xfs',options='rw,dax=always')]))
            elif output.name=='compiler': text='fixture version\n'
            elif output.name.startswith('inventory-'):
                names=runner.REQUIRED if output.name=='inventory-all' else (*runner.HARDWARE,runner.STRESS)
                text='\n'.join(x+': test' for x in names)
            else: text=good(next(x for x in runner.cases() if x['id']==output.name))
            Path(str(output)+'.stdout').write_text(text); Path(str(output)+'.stderr').write_text('')
            if '_placed-exec' in command:
                builder.save(Path(command[command.index('--record')+1]),dict(affinity=list(range(8)),membind_nodes=[0],memory_policy='bind',numactl_show=dict(exit_code=0)))
            return dict(exit_code=int(output.name=='regression-1'),timed_out=False)
        with patch.object(runner,'execute',side_effect=fake): self.assertEqual(runner.run(args),1)
        rows=json.loads((args.output/'results.json').read_text())
        self.assertEqual(len(rows),13); self.assertEqual(rows[0]['status'],'failed')
        self.assertTrue(all(x['status']=='passed' for x in rows[1:]))
        self.assertEqual(json.loads((args.output/'metadata.json').read_text())['attempted_cases'],13)


if __name__=='__main__': unittest.main()
