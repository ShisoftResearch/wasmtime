#!/usr/bin/env python3
"""Reproduce bounded TLC safety checks and deliberate counterexamples."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent
JAR_SHA = '936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88'
CASES = [
    ('safe', 'CxlPersistence', 2, 'none', 'TypeOK NoPartialCommit AcknowledgedDurable RecoveryImage', None),
    ('bad-data-fence', 'CxlPersistence', 1, 'skipDataFence', 'NoPartialCommit', 'NoPartialCommit'),
    ('bad-fence-ack', 'CxlPersistence', 1, 'falseFenceAck', 'AcknowledgedDurable', 'AcknowledgedDurable'),
    ('reach-repeat-recovery', 'CxlPersistence', 2, 'none', 'NeverRecoveredTwice', 'NeverRecoveredTwice'),
    ('ordered', 'WritebackOrder', 0, 'none', 'TypeOK NeverResurrect FenceNotWeakened', None),
    ('bad-stale-writeback', 'WritebackOrder', 0, 'reorderSameWord', 'NeverResurrect', 'NeverResurrect'),
]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--jar', required=True, type=Path)
    p.add_argument('--output', required=True, type=Path)
    args = p.parse_args()
    jar = args.jar.resolve()
    if hashlib.sha256(jar.read_bytes()).hexdigest() != JAR_SHA:
        p.error('unexpected TLC jar hash')
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    results = []
    for name, module, crashes, fault, invariants, expected in CASES:
        with tempfile.TemporaryDirectory(prefix='cxl-tlc-') as temporary:
            run = Path(temporary)
            model = ROOT / (module + '.tla')
            shutil.copy2(model, run / model.name)
            config = ('CONSTANTS\n Fault = "' + fault + '"\n'
                      + (f' MaxCrashes = {crashes}\n' if module == 'CxlPersistence' else '')
                      + f'SPECIFICATION Spec\nINVARIANTS {invariants}\nCHECK_DEADLOCK FALSE\n')
            (run / 'check.cfg').write_text(config)
            command = ['java', '-XX:+UseParallelGC', '-Xmx768m', '-cp', str(jar),
                       'tlc2.TLC', '-workers', '1', '-seed', '20261113', '-fp', '0',
                       '-config', 'check.cfg', model.name]
            proc = subprocess.run(command, cwd=run, text=True, capture_output=True, timeout=60)
            log = proc.stdout + proc.stderr
            (output / (name + '.log')).write_text(log)
            ok = (proc.returncode == 12 and f'Invariant {expected} is violated' in log
                  if expected else proc.returncode == 0 and
                  'Model checking completed. No error has been found.' in log)
            states = re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found', log)
            results.append(dict(case=name, passed=ok, exit_code=proc.returncode,
                                expected_violation=expected, states=states[-1] if states else None,
                                model_sha256=hashlib.sha256(model.read_bytes()).hexdigest(),
                                config=config))
            print(f'{name}: {"PASS" if ok else "FAIL"}', flush=True)
    (output / 'results.json').write_text(json.dumps(dict(jar_sha256=JAR_SHA, results=results), indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1


if __name__ == '__main__':
    raise SystemExit(main())
