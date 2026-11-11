#!/usr/bin/env python3
"""Freeze inputs and real TLC logs; require exact safe/fault/witness outcomes."""
import argparse
import concurrent.futures
import gzip
import hashlib
import json
from pathlib import Path
import platform
import re
import shutil
import subprocess
import time


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output-dir', type=Path, required=True)
    parser.add_argument('--jar', type=Path, required=True)
    parser.add_argument('--timeout', type=int, default=180)
    parser.add_argument('--jobs', type=int, default=2)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    inputs = out / 'inputs'
    inputs.mkdir()
    sources = {p.name: p.read_bytes() for p in root.iterdir()
               if p.suffix in ('.tla', '.cfg') or p.name in ('check.py', 'checks.json')}
    for name, data in sources.items():
        (inputs / name).write_bytes(data)
        (inputs / name).chmod(0o444)
    jar = args.jar.resolve()
    freeze = {
        'inputs': {n: sha(b) for n, b in sorted(sources.items())},
        'jar': str(jar), 'jar_sha256': sha(jar.read_bytes()),
        'java': subprocess.run(['java', '-version'], capture_output=True, text=True).stderr,
        'platform': platform.platform(), 'python': platform.python_version(),
        'git_head': subprocess.run(['git', '-C', str(root), 'rev-parse', 'HEAD'],
                                   capture_output=True, text=True).stdout.strip(),
        'workers_per_case': 1, 'seed': 1, 'fingerprint_index': 0,
    }
    (out / 'freeze.json').write_text(json.dumps(freeze, indent=2) + '\n')
    cases = json.loads(sources['checks.json'])

    def run(case):
        folder = out / case['name']
        folder.mkdir()
        (folder / 'tmp').mkdir()
        command = ['java', '-Djava.io.tmpdir=' + str(folder / 'tmp'), '-Xmx768m', '-XX:+UseParallelGC', '-cp', str(jar),
                   'tlc2.TLC', '-workers', '1', '-seed', '1', '-fp', '0',
                   '-metadir', str(folder / 'states'), '-config',
                   str(inputs / (case['name'] + '.cfg')), str(inputs / case['module'])]
        start = time.monotonic()
        raw = folder / 'tlc.log'
        with raw.open('w') as log:
            try:
                code = subprocess.run(command, cwd=folder, stdout=log,
                    stderr=subprocess.STDOUT, timeout=args.timeout, check=False).returncode
            except subprocess.TimeoutExpired:
                code = None
        data = raw.read_bytes()
        txt = data.decode(errors='replace')
        violations = re.findall(r'Error: Invariant (\w+) is violated', txt)
        errors = re.findall(r'^Error: (.*)$', txt, flags=re.M)
        trace = re.findall(r'State \d+: <([^>]+)>', txt)
        counts = re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found, '
                            r'([\d,]+) states left on queue', txt)
        depth = re.findall(r'The depth of the complete state graph search is (\d+)', txt)
        if case['expect'] == 'pass':
            matched = (code == 0 and 'No error has been found' in txt and counts
                       and counts[-1][2] == '0' and not errors)
        else:
            matched = (code == 12 and violations == [case['invariant']]
                       and len(trace) > 1 and all(
                           e.startswith(('Invariant ', 'The behavior up to this point is:'))
                           for e in errors))
        (out / (case['name'] + '.tlc.log.gz')).write_bytes(gzip.compress(data, mtime=0))
        result = {**case, 'matched': bool(matched), 'returncode': code,
                  'counts': counts[-1] if counts else None,
                  'depth': int(depth[-1]) if depth else None,
                  'violations': violations, 'errors': errors, 'trace': trace,
                  'seconds': time.monotonic() - start, 'command': command,
                  'log_sha256': sha(data)}
        if matched:
            shutil.rmtree(folder)
        print(('PASS ' if matched else 'FAIL ') + case['name'], flush=True)
        return result

    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        results = list(pool.map(run, cases))
    unchanged = (all(sha((inputs / n).read_bytes()) == v
                     for n, v in freeze['inputs'].items())
                 and sha(jar.read_bytes()) == freeze['jar_sha256'])
    report = {'matched': unchanged and all(r['matched'] for r in results),
              'frozen_inputs_unchanged': unchanged, 'checks': results}
    (out / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if report['matched'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
