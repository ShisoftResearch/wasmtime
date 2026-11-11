#!/usr/bin/env python3
"""Check advisory pressure safety, five negative controls, and churn progress."""
import hashlib
import json
from pathlib import Path
import re
import subprocess

root = Path(__file__).resolve().parent
jar = root.parents[1] / 'exclusive-finalization-model/evidence-final/tools/tla2tools.jar'
output = root / 'evidence'
output.mkdir(exist_ok=True)
frozen = {p.name: p.read_bytes() for p in [root / "PressureSampling.tla", root / "check.py"]}
reports = []
for name, fault, invariant, expect in [
    ('Safe', 'none', 'FirstObservation NoUnsafeAdmission NativeAdmission NativeReservation HoldRetained FrozenPublication', 0),
    ('NativeAdmission', 'native-admit', 'NativeAdmission', 12),
    ('InitialAdmission', 'initial-admit', 'FirstObservation', 12),
    ('NativeReservation', 'native-reserve', 'NativeReservation', 12),
    ('PartialHold', 'partial-hold', 'HoldRetained', 12),
    ('StaleReprobe', 'stale-reprobe', 'FrozenPublication', 12),
    ('RollingChurnWitness', 'none', 'NoRollingChurnWitness', 12),
    ('ChurnProgress', 'none', '', 0),
]:
    config = output / (name + '.cfg')
    config.write_text(('SPECIFICATION ChurnSpec\nPROPERTY ScanCompletes\n' if name == 'ChurnProgress' else 'SPECIFICATION Spec\n')
                      + 'CHECK_DEADLOCK FALSE\n'
                      + f'CONSTANT Fault = "{fault}"\n'
                      + (f'INVARIANTS {invariant}\n' if invariant else ''))
    command = ['java', '-Xmx512m', '-cp', str(jar), 'tlc2.TLC', '-workers', '1',
               '-seed', '1', '-fp', '0', '-metadir', str(output / (name + '-states')),
               '-config', str(config), str(root / 'PressureSampling.tla')]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
    log = result.stdout + result.stderr
    (output / (name + '.log')).write_text(log)
    counts = re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', log)
    violations = re.findall(r'Error: Invariant (\w+) is violated', log)
    matched = result.returncode == expect and (
        violations == [invariant] if expect == 12 else bool(counts) and counts[-1][2] == '0')
    reports.append(dict(name=name, matched=matched, exit_code=result.returncode,
                        counts=counts[-1] if counts else None, violations=violations, command=command))
    print(name, matched, counts[-1] if counts else log[-1000:], flush=True)
unchanged = all((root / name).read_bytes() == data for name, data in frozen.items())
report = dict(matched=unchanged and all(r['matched'] for r in reports),
              frozen_inputs_unchanged=unchanged, checks=reports,
              sources_sha256={name: hashlib.sha256(data).hexdigest() for name, data in frozen.items()},
              jar_sha256=hashlib.sha256(jar.read_bytes()).hexdigest())
(output / 'report.json').write_text(json.dumps(report, indent=2)+'\n')
raise SystemExit(0 if report['matched'] else 1)
