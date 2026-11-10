#!/usr/bin/env python3
"""Reproduce the bounded final ABI qualification; does not run the full offset suite."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shlex
import subprocess
import time

ROOT = Path(__file__).resolve().parents[4]
GROUPS = [
    'transaction_stack_roots::tests', 'transaction_host_roots::tests',
    'direct_extern_roots::tests', 'transaction::direct_address::tests',
    'transaction::direct_gc::tests', 'persist::direct_address::tests',
    'persist::direct_append::tests', 'persist::direct_graph::tests',
    'block_region::direct_append::tests', 'append_policy::unsealed_recovery::tests',
    'transaction::components::tests', 'libcalls::snapshot_tests',
    'transaction_compile_policy', 'gc::enabled::rooting::tests',
    'mvcc_snapshot_aliases_keep_identity', 'mvcc_snapshot_prepare_rejects_physical',
    'direct_extern_history_pins_bridge',
    'transaction_nested_tblock_reuses_outer_permissioned_local_without_reacquiring',
    'transaction_tblock_clears_permissioned_locals_on_successful_exits',
    'transaction_tblock_clears_permissioned_transaction_local_on_success',
    'transaction_tblock_permission_aliases_survive_without_authority',
    'transaction_tblock_permissioned_locals_restore_on_abort',
    'transaction_native_exception_payloads_are_not_gc_pointers',
    'durable_transaction_extern_ref_publishes_through_ttable',
    'plain_transaction_extern_ref_publication_requires_durable_identity',
    'transaction_tany_table_publishes_externalized_durable_extern',
    'pglobal_static_initializers_publish_transaction_handles_and_survive_reopen',
    'retained_store_reopen_inventory_includes_unrooted_post_e_publication',
    'transaction_boundary_ti31_result_roundtrips_without_gc',
]


def inputs():
    names = subprocess.check_output(
        ['git', 'ls-files', '-cz', '--others', '--exclude-standard'], cwd=ROOT
    ).decode().split('\0')
    return {name: hashlib.sha256((ROOT / name).read_bytes()).hexdigest()
            for name in sorted(set(names) - {''})
            if Path(name).suffix in ('.rs', '.toml', '.lock', '.py')}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--target-dir', type=Path, required=True)
    parser.add_argument('--output-dir', type=Path, required=True)
    args = parser.parse_args()
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    base = ['cargo', 'test', '--offline', '--locked', '-j4', '--target-dir',
            str(args.target_dir.resolve())]

    def test(package='wasmtime', features='', integration=False, filters=()):
        command = base + ['-p', package]
        if features:
            command += ['--features', features]
        command += ['--test', 'transaction_offset_refs'] if integration else ['--lib']
        return command + ['--', '--test-threads=4', *filters]

    rows = [
        ('default-full-library', test()),
        ('table-mvcc-full-library', test(features='transaction-mvcc')),
        ('offset-qualified-library', test(features='transaction-address-offset,call-hook', filters=GROUPS)),
        ('offset-mvcc-qualified-library', test(features='transaction-address-offset,transaction-mvcc,call-hook', filters=GROUPS)),
        ('offset-native-file', test(features='transaction-address-offset', integration=True)),
        ('offset-mvcc-native-file', test(features='transaction-address-offset,transaction-mvcc', integration=True)),
        ('environ-native-stack-maps', test('wasmtime-environ', 'compile,transaction', filters=['stack_maps'])),
        ('environ-offset-stack-maps', test('wasmtime-environ', 'compile,transaction-address-offset', filters=['stack_maps'])),
        ('cranelift-offset-stack-maps', test('wasmtime-internal-cranelift', 'host-arch,transaction-address-offset', filters=['stack_map_tests'])),
    ]
    frozen = inputs()
    (out / 'inputs.json').write_text(json.dumps(frozen, indent=2) + '\n')
    report = {
        'scope': 'Full default/table-MVCC library suites; selected supported offset library cases, native-file integration, and compiler stack maps. Not the full offset suite or all policy combinations.',
        'base_commit': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT).decode().strip(),
        'inputs_sha256': hashlib.sha256((out / 'inputs.json').read_bytes()).hexdigest(),
        'toolchain': subprocess.check_output(['rustc', '-Vv'], cwd=ROOT).decode(),
        'rows': [],
    }
    for name, command in rows:
        print('START', name, flush=True)
        started = time.time()
        path = out / (name + '.log')
        with path.open('w') as log:
            log.write('$ ' + shlex.join(command) + '\n')
            log.flush()
            result = subprocess.run(command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
        content = path.read_text()
        counts = re.findall(r'test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored', content)
        row = {'name': name, 'command': command, 'returncode': result.returncode,
               'seconds': round(time.time() - started, 2), 'inputs_unchanged': frozen == inputs(),
               'log_sha256': hashlib.sha256(path.read_bytes()).hexdigest()}
        if counts:
            row.update(zip(('passed', 'failed', 'ignored'), map(int, counts[-1])))
        row['qualified'] = (result.returncode == 0 and row['inputs_unchanged']
                            and row.get('passed', 0) > 0 and row.get('failed') == 0)
        report['rows'].append(row)
        (out / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
        print('END', name, json.dumps(row), flush=True)
        if not row['qualified']:
            return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
