#!/usr/bin/env python3
"""Snapshot and execute the interleaved-view logical protocol checks, with exact fault outcomes."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def sha(data):
    return hashlib.sha256(data).hexdigest()


def write_json(path, value):
    temporary = path.with_suffix(path.suffix + '.tmp')
    temporary.write_text(json.dumps(value, indent=2) + '\n')
    os.replace(temporary, path)


def is_subsequence(expected, events):
    remaining = iter(events)
    return all(any(event == want for event in remaining) for want in expected)


def config_constants(data):
    text = data.decode('utf-8')
    constants = {}
    for name in ('Scenario', 'Fault', 'MaxCrashes', 'CrashScope'):
        values = re.findall(r'^\s*' + name + r'\s*=\s*("[^"\n]*"|[0-9]+)\s*$', text, re.M)
        if len(values) != 1:
            raise ValueError(f'expected exactly one assignment for {name}')
        constants[name] = json.loads(values[0])
    return constants


def oracle_constants(check):
    return {'Scenario': check['scenario'], 'Fault': check['fault'],
            'MaxCrashes': check['max_crashes'], 'CrashScope': check['crash_scope']}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jar', type=Path, default=Path.home() / '.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar')
    parser.add_argument('--workers', type=int, default=2)
    parser.add_argument('--timeout', type=int, default=120)
    parser.add_argument('--output-dir', type=Path)
    parser.add_argument('--check', action='append')
    parser.add_argument('--frozen-inputs', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    if args.workers < 1 or args.timeout < 1:
        parser.error('workers and timeout must be positive')

    if not args.frozen_inputs:
        cache = Path.home() / '.cache/wasmtime-gc-tlc'
        cache.mkdir(parents=True, exist_ok=True)
        output = (args.output_dir or Path(tempfile.mkdtemp(prefix='interleaved-view-', dir=cache))).resolve()
        repository = root.parents[2]
        if output == repository or repository in output.parents:
            parser.error('output must be outside the repository')
        if output.exists() and any(output.iterdir()):
            parser.error('refusing reused nonempty output directory')
        output.mkdir(parents=True, exist_ok=True)
        try:
            with (output / '.owner').open('x') as owner:
                owner.write(str(os.getpid()) + '\n')
        except FileExistsError:
            parser.error('output already reserved by another invocation')

        # Read live inputs exactly once. Execute the captured runner, not this
        # bootstrap's already-loaded code, so its recorded hash is meaningful.
        captured = {'check.py': Path(__file__).read_bytes(),
                    'checks.json': (root / 'checks.json').read_bytes(),
                    'oracle.py': (root / 'oracle.py').read_bytes()}
        checks = json.loads(captured['checks.json'])
        names = {c['name'] for c in checks}
        if len(names) != len(checks) or (args.check and set(args.check) - names):
            parser.error('duplicate/unknown check name')
        for check in checks:
            if not re.fullmatch(r'[A-Za-z0-9_-]+', check['name']):
                parser.error('invalid check name')
            for field in ('module', 'config'):
                name = check[field]
                if Path(name).name != name or not re.fullmatch(r'[A-Za-z0-9_.-]+', name):
                    parser.error('input paths must be plain local filenames')
                if name not in captured:
                    captured[name] = (root / name).read_bytes()
            if config_constants(captured[check['config']]) != oracle_constants(check):
                parser.error(f"TLC/oracle parameters disagree: {check['name']}")
        jar_bytes = args.jar.read_bytes()
        inputs = output / 'inputs'
        tools = output / 'tools'
        inputs.mkdir()
        tools.mkdir()
        for name, data in captured.items():
            (inputs / name).write_bytes(data)
            (inputs / name).chmod(0o444)
        jar = tools / 'tla2tools.jar'
        jar.write_bytes(jar_bytes)
        jar.chmod(0o444)
        command = [sys.executable, str(inputs / 'check.py'), '--frozen-inputs',
                   '--output-dir', str(output), '--workers', str(args.workers),
                   '--timeout', str(args.timeout)]
        for name in args.check or []:
            command += ['--check', name]
        freeze = {'source_directory': str(root), 'source_jar': str(args.jar.resolve()),
                  'inputs': {name: sha(data) for name, data in sorted(captured.items())},
                  'jar_sha256': sha(jar_bytes), 'bootstrap_command': sys.argv,
                  'snapshot_runner_command': command}
        write_json(output / 'freeze.json', freeze)
        (output / 'freeze.json').chmod(0o444)
        inputs.chmod(0o555)
        tools.chmod(0o555)
        return subprocess.run(command, check=False).returncode

    # Child execution is confined to the newly captured immutable source set.
    output = args.output_dir.resolve()
    if root.name != 'inputs' or root.parent != output or not (output / '.owner').is_file():
        parser.error('--frozen-inputs is internal to a newly reserved snapshot')
    freeze_path = output / 'freeze.json'
    freeze_bytes = freeze_path.read_bytes()
    freeze = json.loads(freeze_bytes)
    frozen = {name: (root / name).read_bytes() for name in freeze['inputs']}
    jar = output / 'tools/tla2tools.jar'
    assert all(sha(data) == freeze['inputs'][name] for name, data in frozen.items())
    assert sha(jar.read_bytes()) == freeze['jar_sha256']
    checks = json.loads(frozen['checks.json'])
    version = subprocess.run(['java', '-version'], capture_output=True, text=True, check=True)
    report = {'gate': 'interleaved-view', 'java_version': version.stderr.strip(),
              'python_version': sys.version, 'freeze_sha256': sha(freeze_bytes),
              'jar_sha256': freeze['jar_sha256'], 'input_sha256': freeze['inputs'],
              'manifest_sha256': sha(frozen['checks.json']),
              'runner_sha256': sha(frozen['check.py']), 'checks': []}
    oracle_report = output / 'oracle.json'
    oracle_command = [sys.executable, str(root / 'oracle.py'),
                      '--manifest', str(root / 'checks.json'), '--output', str(oracle_report)]
    for name in args.check or []:
        oracle_command += ['--check', name]
    oracle_log = output / 'oracle.log'
    with oracle_log.open('w') as stream:
        try:
            oracle_code = subprocess.run(oracle_command, cwd=root, stdout=stream,
                                         stderr=subprocess.STDOUT, timeout=args.timeout,
                                         check=False).returncode
        except subprocess.TimeoutExpired:
            oracle_code = None
    oracle_result = json.loads(oracle_report.read_bytes()) if oracle_report.exists() else {}
    selected = [c['name'] for c in checks if not args.check or c['name'] in args.check]
    oracle_matched = (oracle_code == 0 and oracle_result.get('matched') is True
                      and [c['name'] for c in oracle_result.get('checks', [])] == selected
                      and all(c['matched'] is True for c in oracle_result['checks'])
                      and oracle_result['oracle_sha256'] == freeze['inputs']['oracle.py']
                      and oracle_result['manifest_sha256'] == freeze['inputs']['checks.json'])
    report['oracle'] = {'command': oracle_command, 'returncode': oracle_code,
        'matched': oracle_matched, 'report': str(oracle_report),
        'report_sha256': sha(oracle_report.read_bytes()) if oracle_report.exists() else None,
        'log': str(oracle_log), 'log_sha256': sha(oracle_log.read_bytes())}
    print(f"{'PASS' if oracle_matched else 'FAIL'} executable graph oracle", flush=True)
    for check in checks:
        if args.check and check['name'] not in args.check:
            continue
        case = output / check['name']
        case.mkdir()  # Reusing a case is also forbidden.
        model, config = root / check['module'], root / check['config']
        actual_constants = config_constants(frozen[check['config']])
        parameters_matched = actual_constants == oracle_constants(check)
        command = ['java', '-Xmx512m', '-XX:+UseParallelGC', '-cp', str(jar),
                   'tlc2.TLC', '-workers', str(args.workers), '-seed', '1', '-fp', '0',
                   '-metadir', str(case / 'states'), '-config', str(config), str(model)]
        log = case / 'tlc.log'
        start = time.monotonic()
        code, timed_out = None, False
        with log.open('w') as stream:
            try:
                code = subprocess.run(command, cwd=root, stdout=stream,
                                      stderr=subprocess.STDOUT, timeout=args.timeout,
                                      check=False).returncode
            except subprocess.TimeoutExpired:
                timed_out = True
        log_bytes = log.read_bytes()
        text = log_bytes.decode(errors='replace')
        violations = re.findall(r'Error: Invariant (\w+) is violated', text)
        events = re.findall(r'event\s*\|->\s*"([^"]+)"', text)
        counterexample = ('Error: The behavior up to this point is:' in text
                          and 'State 1: <Initial predicate>' in text and len(events) > 1)
        trace_matched = is_subsequence(check['trace_subsequence'], events)
        if check['expect'] == 'pass':
            matched = (code == 0 and 'No error has been found' in text
                       and '0 states left on queue.' in text and not violations)
        elif check['expect'] == 'invariant':
            matched = (code == 12 and violations == [check['invariant']]
                       and counterexample and trace_matched)
        else:
            raise ValueError('unsupported expected outcome')
        counts = re.findall(r'[\d,]+ states generated, [\d,]+ distinct states found[^\n]*', text)
        matched = matched and parameters_matched
        report['checks'].append({**check, 'matched': matched and not timed_out,
            'returncode': code, 'timed_out': timed_out,
            'tlc_constants': actual_constants, 'oracle_parameters_matched': parameters_matched,
            'model_sha256': sha(frozen[check['module']]),
            'config_sha256': sha(frozen[check['config']]),
            'command': command, 'cwd': str(root), 'log': str(log),
            'log_sha256': sha(log_bytes), 'elapsed_seconds': round(time.monotonic()-start, 3),
            'observed_invariants': violations, 'counterexample': counterexample,
            'trace_matched': trace_matched, 'trace_events': events,
            'counts': counts[-1] if counts else None})
        write_json(output / 'report.json', report)
        print(f"{'PASS' if matched and not timed_out else 'FAIL'} {check['name']} ({check['expect']})", flush=True)
    unchanged = all(sha((root / name).read_bytes()) == digest for name, digest in freeze['inputs'].items())
    unchanged = unchanged and sha(jar.read_bytes()) == freeze['jar_sha256']
    report['frozen_inputs_unchanged'] = unchanged
    report['matched'] = (unchanged and oracle_matched and bool(report['checks'])
                         and all(c['matched'] for c in report['checks']))
    write_json(output / 'report.json', report)
    print(f"Report: {output / 'report.json'}")
    return int(not report['matched'])


if __name__ == '__main__':
    raise SystemExit(main())
