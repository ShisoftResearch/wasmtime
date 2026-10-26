#!/usr/bin/env python3
"""Run finite rollover checks; only the exact expected invariant is accepted."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jar', type=Path, default=Path.home()/'.local/lib/tla2tools.jar')
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    source = Path(__file__).resolve().parent
    output = args.output.resolve()
    if output.is_relative_to(source.parents[2]):
        parser.error('output must be outside the repository')
    output.mkdir(parents=True, exist_ok=False)
    inputs = sorted([*source.glob('*.tla'), *source.glob('*.cfg'), source/'checks.json', Path(__file__).resolve()])
    snapshots = {p.name: p.read_bytes() for p in inputs}
    hashes = {name: hashlib.sha256(data).hexdigest() for name, data in snapshots.items()}
    # Execute frozen copies, so concurrent edits cannot change recorded evidence.
    for name, data in snapshots.items():
        (output/name).write_bytes(data)
    rows = []
    for case in json.loads((output/'checks.json').read_text()):
        command = ['java', '-Xmx512m', '-XX:+UseParallelGC', '-cp', str(args.jar.resolve()),
                   'tlc2.TLC', '-workers', '2', '-metadir', str(output/(case['name']+'-states')),
                   '-config', case['config'], 'ControlRollover.tla']
        try:
            result = subprocess.run(command, cwd=output, capture_output=True, text=True, timeout=120)
            text = result.stdout + result.stderr
            expected = case['expected_invariant']
            violations = re.findall(r'Invariant (\w+) is violated', text)
            matched = (result.returncode == 0 and 'Model checking completed. No error has been found.' in text) if expected is None else (result.returncode != 0 and violations == [expected])
            row = dict(case, matched=matched, returncode=result.returncode, command=command)
        except subprocess.TimeoutExpired as error:
            text = str(error)
            row = dict(case, matched=False, timeout=True, command=command)
        log = output/(case['name']+'.log')
        log.write_text(text)
        row['log_sha256'] = hashlib.sha256(log.read_bytes()).hexdigest()
        rows.append(row)
        print(case['name'], 'matched' if row['matched'] else 'FAILED', flush=True)
    report = {'source_sha256': hashes, 'jar_sha256': hashlib.sha256(args.jar.read_bytes()).hexdigest(), 'checks': rows}
    (output/'report.json').write_text(json.dumps(report, indent=2)+'\n')
    raise SystemExit(0 if all(r['matched'] for r in rows) else 1)


if __name__ == '__main__':
    main()
