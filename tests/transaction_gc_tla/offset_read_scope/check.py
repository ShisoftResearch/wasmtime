#!/usr/bin/env python3
"""Bounded admission/cache checks with exact negative and witness controls."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', '/home/shisoft/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar'))
CASES = {}


def case(name, scenario='all', fault='None', scopes=1, end=8, image=True, expect=None):
    CASES[name] = (dict(Fault=fault, MaxScopes=scopes, Scenario=scenario,
                       RequestEnd=end, ValidImage=image), expect)


case('safe_basic')
case('safe_remap', scenario='remap')
case('safe_publication', scenario='publication')
case('safe_reentry', scenario='reentry', scopes=2)
case('safe_descriptor', scenario='descriptor', scopes=2)
case('safe_bounds', end=24)
case('safe_bad_image', image=False)
case('bad_drop_user', fault='DropUser', expect='ReadsAuthorized')
case('bad_drop_lease', fault='DropLease', expect='ReadsAuthorized')
case('bad_cache_pointer', scenario='remap', fault='CachePointer', expect='ReadsMapped')
case('bad_byte_lock', scenario='remap', fault='NoByteLock', expect='ReadsMapped')
case('bad_cache_forward', scenario='publication', fault='CacheForward', expect='MutableFresh')
case('bad_cache_outcome', scenario='publication', fault='CacheOutcome', expect='MutableFresh')
case('bad_cross_scope', scenario='reentry', scopes=2, fault='CrossScope', expect='ReadsAuthorized')
case('bad_descriptor', scenario='descriptor', scopes=2, fault='OldDescriptor', expect='ReadsAuthorized')
case('bad_chunk_bounds', end=24, fault='ChunkBounds', expect='ObjectBounds')
case('bad_unvalidated', image=False, fault='Unvalidated', expect='ReadsAuthorized')
case('witness_read', expect='NoReadWitness')
case('witness_remap', scenario='remap', expect='NoRemapReadWitness')
case('witness_grow', scenario='remap', expect='NoGrowingReadWitness')
case('witness_commit', scenario='publication', expect='NoCommitReadWitness')
case('witness_append', scenario='publication', expect='NoAppendReadWitness')
case('witness_new_epoch', scenario='reentry', scopes=2, expect='NoNewEpochReadWitness')
case('witness_reject', image=False, expect='NoRejectWitness')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    for name, (constants, expect) in CASES.items():
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        for key, value in constants.items():
            value = ('TRUE' if value else 'FALSE') if type(value) is bool else (
                str(value) if type(value) is int else json.dumps(value))
            text += f' {key} = {value}\n'
        text += 'CHECK_DEADLOCK FALSE\nINVARIANTS\n '
        text += (expect or 'ReadsAuthorized\n ReadsMapped\n ObjectBounds\n MutableFresh\n ByteGuard') + '\n'
        (HERE / (name + '.cfg')).write_text(text)
    sources = [*sorted(HERE.glob('*.tla')), *sorted(HERE.glob('*.cfg')), Path(__file__)]
    before = {p.name: sha(p) for p in sources}
    results = []
    for name in sys.argv[1:] or CASES:
        expect = CASES[name][1]
        with tempfile.TemporaryDirectory(prefix='offset-read-scope-tlc-') as states:
            command = ['java', '-XX:+UseParallelGC', '-Xmx2g', '-cp', str(JAR), 'tlc2.TLC',
                       '-workers', '1', '-metadir', states, '-config', name+'.cfg', 'ReadScope.tla']
            try:
                run = subprocess.run(command, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, timeout=180)
                output, code = run.stdout, run.returncode
            except subprocess.TimeoutExpired as error:
                output = error.stdout or b''
                if isinstance(output, bytes):
                    output = output.decode(errors='replace')
                output += '\nTIMEOUT: incomplete search, not a passing result.\n'
                code = -1
        log = evidence / (name + '.log')
        log.write_text(output)
        found = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', output)
        passed = (code == 0 and 'No error has been found' in output) if expect is None else (
            code == 12 and f'Invariant {expect} is violated' in output)
        result = dict(case=name, expected_invariant=expect, exit_code=code, passed=passed,
                      log_sha256=sha(log), counts=dict(zip(['generated', 'distinct', 'queued'],
                      [int(n.replace(',', '')) for n in found.groups()])) if found else None)
        results.append(result)
        print(json.dumps(result), flush=True)
        if not passed:
            print(output[-5000:], flush=True)
    after = {p.name: sha(p) for p in sources}
    passed = before == after and all(r['passed'] for r in results)
    report = dict(passed=passed, source_unchanged=before == after, source_sha256=after,
                  jar=str(JAR), jar_sha256=sha(JAR), results=results,
                  java=subprocess.run(['java', '-version'], text=True, stdout=subprocess.PIPE,
                                      stderr=subprocess.STDOUT).stdout)
    (evidence / ('subset-checks.json' if sys.argv[1:] else 'checks.json')).write_text(json.dumps(report, indent=2)+'\n')
    return 0 if passed else 1


if __name__ == '__main__':
    raise SystemExit(main())
