#!/usr/bin/env python3
"""Run bounded TLC jobs; expected counterexamples are checked, never called passes.
All generated files remain inside this model directory. No runtime/remote work.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
DEFAULT_JAR = Path('/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar')

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('cases', nargs='*', help='cfg stems; default: every cfg')
    ap.add_argument('--jar', type=Path, default=Path(os.environ.get('TLA2TOOLS_JAR', DEFAULT_JAR)))
    ap.add_argument('--output', default='evidence/final')
    ap.add_argument('--timeout', type=int, default=180)
    args = ap.parse_args()
    jar = args.jar.resolve()
    if not jar.is_file():
        ap.error(f'missing jar: {jar}')
    out = (HERE / args.output).resolve()
    if not out.is_relative_to(HERE):
        ap.error('output must be inside model directory')
    out.mkdir(parents=True, exist_ok=True)
    cfgs = [HERE / 'cfg' / f'{c}.cfg' for c in args.cases] if args.cases else sorted((HERE / 'cfg').glob('*.cfg'))
    inputs = [*sorted(HERE.glob('*.tla')), *sorted((HERE / 'cfg').glob('*.cfg')), HERE / 'run.py']
    receipt = {'schema': 1, 'source_commit': subprocess.check_output(['git','rev-parse','HEAD'], cwd=HERE, text=True).strip(),
               'jar': str(jar), 'jar_sha256': sha(jar),
               'java': subprocess.run(['java','-version'], capture_output=True, text=True).stderr.strip(),
               'inputs_sha256': {str(p.relative_to(HERE)): sha(p) for p in inputs}, 'runs': []}
    failed = False
    for cfg in cfgs:
        name = cfg.stem
        conf = cfg.read_text()
        module = 'Retention.tla' if name.startswith(('gc-', 'witness-gc-')) else 'ForwardChain.tla'
        expected = None
        if name.startswith('witness-'):
            expected = 'WitnessAbsent'
        elif 'mutant-' in name:
            expected = re.search(r'^INVARIANTS? (\w+)', conf, re.M).group(1)
        cmd = ['java','-XX:+UseParallelGC','-Xmx2g','-cp',str(jar),'tlc2.TLC',
               '-workers','1','-seed','1','-config',str(cfg.relative_to(HERE)),
               '-metadir',str((out / f'{name}.states').relative_to(HERE)),module]
        log = out / f'{name}.log'
        start = time.time()
        timed_out = False
        with log.open('w') as f:
            try:
                rc = subprocess.run(cmd, cwd=HERE, stdout=f, stderr=subprocess.STDOUT, timeout=args.timeout).returncode
            except subprocess.TimeoutExpired:
                rc, timed_out = None, True
        body = log.read_text()
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', body)
        violation = re.search(r'Invariant (\w+) is violated', body)
        actual = violation.group(1) if violation else None
        ok = ((rc == 12 and actual == expected) if expected else
              (rc == 0 and 'Model checking completed. No error has been found.' in body and counts and counts[3] == '0'))
        ok = bool(ok and not timed_out)
        item = {'case': name, 'module': module, 'kind': 'witness' if name.startswith('witness-') else ('negative' if expected else 'safe'),
                'command': shlex.join(cmd), 'cwd': str(HERE), 'exit_code': rc,
                'expected_violation': expected, 'actual_violation': actual, 'matched_expectation': ok,
                'timeout': timed_out, 'elapsed_seconds': round(time.time()-start,3),
                'generated': int(counts[1].replace(',','')) if counts else None,
                'distinct': int(counts[2].replace(',','')) if counts else None,
                'queue': int(counts[3].replace(',','')) if counts else None,
                'log': str(log.relative_to(HERE)), 'log_sha256': sha(log)}
        receipt['runs'].append(item)
        (out / 'receipt.json').write_text(json.dumps(receipt, indent=2)+'\n')
        print(f'{name}: {"MATCH" if ok else "UNEXPECTED"} rc={rc} distinct={item["distinct"]} violation={actual}', flush=True)
        failed |= not ok
    receipt['all_matched'] = not failed
    (out / 'receipt.json').write_text(json.dumps(receipt, indent=2)+'\n')
    return int(failed)

if __name__ == '__main__':
    sys.exit(main())
