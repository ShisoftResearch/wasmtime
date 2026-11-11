#!/usr/bin/env python3
"""Freeze and check the concurrent-finalization protocol and negative controls."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import re
import subprocess


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jar', type=Path, required=True)
    parser.add_argument('--output-dir', type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=False)
    inputs = output / 'inputs'
    inputs.mkdir()
    sources = {name: (root / name).read_bytes()
               for name in ['ConcurrentFinalization.tla', 'checks.json', 'check.py']}
    for name, data in sources.items():
        (inputs / name).write_bytes(data)
    jar = args.jar.resolve()
    freeze = {'inputs': {name: sha(data) for name, data in sources.items()},
              'jar': str(jar), 'jar_sha256': sha(jar.read_bytes()),
              'java': subprocess.run(['java', '-version'], capture_output=True,
                                     text=True, check=True).stderr}
    (output / 'freeze.json').write_text(json.dumps(freeze, indent=2) + '\n')

    def run(case):
        folder = output / case['name']
        folder.mkdir()
        (folder / 'tmp').mkdir()
        config = inputs / (case['name'] + '.cfg')
        config.write_text('SPECIFICATION Spec\nCHECK_DEADLOCK FALSE\n'
                          + 'CONSTANT Addressing = "' + case['mode'] + '"\n'
                          + 'CONSTANT Fault = "' + case['fault'] + '"\n'
                          + 'INVARIANTS ' + ' '.join(case['invariants']) + '\n')
        command = ['java', '-Djava.io.tmpdir=' + str(folder / 'tmp'),
                   '-Xmx512m', '-XX:+UseParallelGC', '-cp', str(jar),
                   'tlc2.TLC', '-workers', '1', '-seed', '1', '-fp', '0',
                   '-metadir', str(folder / 'states'), '-config', str(config),
                   str(inputs / 'ConcurrentFinalization.tla')]
        with (folder / 'tlc.log').open('w') as log:
            result = subprocess.run(command, cwd=folder, stdout=log,
                                    stderr=subprocess.STDOUT, timeout=120)
        data = (folder / 'tlc.log').read_bytes()
        log = data.decode()
        violations = re.findall(r'Error: Invariant (\w+) is violated', log)
        counts = re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', log)
        if case['expect'] == 'pass':
            matched = result.returncode == 0 and bool(counts) and counts[-1][2] == '0'
        else:
            matched = result.returncode == 12 and violations == case['invariants']
        report = {**case, 'matched': matched, 'returncode': result.returncode,
                  'violations': violations, 'counts': counts[-1] if counts else None,
                  'command': command, 'log_sha256': sha(data),
                  'config_sha256': sha(config.read_bytes())}
        print(('PASS ' if matched else 'FAIL ') + case['name'], flush=True)
        return report

    with ThreadPoolExecutor(max_workers=4) as pool:
        reports = list(pool.map(run, json.loads(sources['checks.json'])))
    unchanged = all(sha((inputs / name).read_bytes()) == value
                    for name, value in freeze['inputs'].items())
    unchanged = unchanged and sha(jar.read_bytes()) == freeze['jar_sha256']
    report = {'matched': unchanged and all(item['matched'] for item in reports),
              'frozen_inputs_unchanged': unchanged, 'checks': reports}
    (output / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if report['matched'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
