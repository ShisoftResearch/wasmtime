#!/usr/bin/env python3
"""Freeze inputs/source, run TLC, and require exact named counterexamples.

All writes are confined to a new output directory inside this model directory.
Fault and witness runs succeed only on TLC exit 12 and the requested invariant.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import time


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    root = Path(__file__).resolve().parent
    repo = root.parents[3]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', default='evidence-final')
    parser.add_argument('--jar', type=Path, default=Path.home() / '.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar')
    parser.add_argument('--timeout', type=int, default=240)
    args = parser.parse_args()
    out = (root / args.output).resolve()
    if root not in out.parents:
        raise ValueError('output must be a new directory inside model ownership')
    out.mkdir(exist_ok=False)
    inputs = out / 'inputs'
    inputs.mkdir()
    source_paths = [
        'block_region/control_reservation.rs',
        'block_region/append_receipt.rs',
        'block_region/control_reservation/verification_tests.rs',
        'block_region/append_policy/capture/installation.rs',
        'recovery/control.rs', 'recovery/control/attempts.rs',
        'recovery/control/inventory.rs', 'recovery/control/semantic.rs',
        'recovery/control/carriers.rs',
    ]
    tmemory = repo / 'crates/wasmtime/src/runtime/vm/memory/tmemory'
    sources = {}
    for relative in source_paths:
        path = tmemory / relative
        data = path.read_bytes()
        dest = out / 'runtime-source' / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        sources[str(path.relative_to(repo))] = sha(data)
    for path in sorted(root.iterdir()):
        if path.suffix in ('.tla', '.cfg') or path.name in ('check.py', 'checks.json'):
            shutil.copyfile(path, inputs / path.name)
    jar = args.jar.resolve()
    (out / 'tools').mkdir()
    shutil.copyfile(jar, out / 'tools/tla2tools.jar')
    frozen_jar = out / 'tools/tla2tools.jar'
    freeze = {
        'git_head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=repo, text=True).strip(),
        'git_status_before': subprocess.check_output(['git', 'status', '--short'], cwd=repo, text=True),
        'runtime_source_sha256': sources,
        'inputs_sha256': {p.name: sha(p.read_bytes()) for p in inputs.iterdir()},
        'jar_origin': str(jar), 'jar_sha256': sha(frozen_jar.read_bytes()),
        'java': subprocess.run(['java', '-version'], capture_output=True, text=True).stderr,
    }
    (out / 'freeze.json').write_text(json.dumps(freeze, indent=2) + '\n')
    cases = json.loads((inputs / 'checks.json').read_text())

    def run(case):
        folder = out / case['name']
        folder.mkdir()
        (folder / 'tmp').mkdir()
        command = ['java', '-Djava.io.tmpdir=' + str(folder / 'tmp'), '-Xmx512m',
                   '-XX:+UseParallelGC', '-cp', str(frozen_jar), 'tlc2.TLC',
                   '-workers', '1', '-seed', '1', '-fp', '0',
                   '-metadir', str(folder / 'states'),
                   '-config', str(inputs / (case['name'] + '.cfg')),
                   str(inputs / case['module'])]
        start = time.monotonic()
        with (folder / 'tlc.log').open('w') as log:
            try:
                code = subprocess.run(command, cwd=folder, stdout=log, stderr=subprocess.STDOUT,
                                      timeout=args.timeout, check=False).returncode
            except subprocess.TimeoutExpired:
                code = None
        data = (folder / 'tlc.log').read_bytes()
        txt = data.decode(errors='replace')
        violations = re.findall(r'Error: Invariant (\w+) is violated', txt)
        trace = re.findall(r'State \d+: <([^>]+)>', txt)
        counts = re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', txt)
        if case['expect'] == 'pass':
            matched = code == 0 and 'No error has been found' in txt and counts and counts[-1][2] == '0' and not violations
        else:
            matched = code == 12 and violations == [case['invariant']] and len(trace) > 1
        result = dict(case, matched=bool(matched), returncode=code,
                      counts=counts[-1] if counts else None, violations=violations,
                      trace=trace, seconds=time.monotonic() - start,
                      command=command, log_sha256=sha(data))
        # Keep exact full traces in deterministic compressed logs; scratch is
        # not evidence. Only remove directories created by this run.
        (folder / 'tlc.log.gz').write_bytes(gzip.compress(data, mtime=0))
        (folder / 'tlc.log').unlink()
        shutil.rmtree(folder / 'tmp')
        shutil.rmtree(folder / 'states', ignore_errors=True)
        print(('PASS ' if matched else 'FAIL ') + case['name'], flush=True)
        return result

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(run, cases))
    unchanged = all(sha((inputs / n).read_bytes()) == h for n, h in freeze['inputs_sha256'].items())
    runtime_unchanged = all(sha((repo / n).read_bytes()) == h for n, h in sources.items())
    report = {'matched': unchanged and runtime_unchanged and all(r['matched'] for r in results),
              'inputs_unchanged': unchanged, 'runtime_unchanged': runtime_unchanged,
              'checks': results}
    (out / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    manifest = {str(p.relative_to(out)): sha(p.read_bytes()) for p in sorted(out.rglob('*')) if p.is_file()}
    (out / 'SHA256.json').write_text(json.dumps(manifest, indent=2) + '\n')
    for path in out.rglob('*'):
        if path.is_file():
            path.chmod(0o444)
    return 0 if report['matched'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
