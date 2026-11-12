#!/usr/bin/env python3
"""Check post-lease complete touched-span authentication before proof reuse."""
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
CASES = {
    'source_safe': ('None', 1, False, 2, 16, None),
    'source_safe_stale_generation': ('None', 2, False, 2, 16, None),
    'source_safe_corrupt_member': ('None', 1, True, 2, 16, None),
    'source_safe_short_lease': ('None', 1, False, 1, 16, None),
    'source_safe_truncated_tail': ('None', 1, False, 2, 8, None),
    'source_bad_before_pin': ('BeforePin', 1, False, 2, 16, 'CopiesAuthenticated'),
    'source_bad_head_only': ('HeadOnly', 1, True, 2, 16, 'CopiesAuthenticated'),
    'source_bad_short_lease': ('IgnoreSpan', 1, False, 1, 16, 'CopiesProtected'),
    'source_bad_capacity_tail': ('CapacityTail', 1, False, 2, 8, 'CopiesAuthenticated'),
    'source_witness_copy': ('None', 1, False, 2, 16, 'NoCopyWitness'),
    'source_witness_reuse_reject': ('None', 1, False, 2, 16, 'NoReuseRejectWitness'),
    'source_witness_span_reject': ('None', 1, False, 1, 16, 'NoSpanRejectWitness'),
    'source_witness_member_reject': ('None', 1, True, 2, 16, 'NoCorruptMemberRejectWitness'),
}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    output = HERE / 'evidence'
    output.mkdir(exist_ok=True)
    for name, (fault, gen, corrupt, span, tail, expected) in CASES.items():
        cfg = ('SPECIFICATION Spec\nCONSTANTS\n Fault = '+json.dumps(fault)+
               f'\n InitialGeneration = {gen}\n CorruptMember = {str(corrupt).upper()}\n'
               f' LeaseSpan = {span}\n DurableTail = {tail}\nCHECK_DEADLOCK FALSE\nINVARIANTS\n '+
               (expected or 'CopiesAuthenticated\n CopiesProtected')+'\n')
        (HERE/(name+'.cfg')).write_text(cfg)
    sources = [HERE/'SourceProof.tla',Path(__file__),*sorted(HERE.glob('source_*.cfg'))]
    before = {p.name:sha(p) for p in sources}
    results = []
    for name in sys.argv[1:] or CASES:
        expected = CASES[name][-1]
        with tempfile.TemporaryDirectory(prefix='source-proof-tlc-') as states:
            command = ['java','-XX:+UseParallelGC','-Xmx1g','-cp',str(JAR),'tlc2.TLC',
                       '-workers','1','-metadir',states,'-config',name+'.cfg','SourceProof.tla']
            try:
                run = subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT,timeout=120)
                text, code = run.stdout, run.returncode
            except subprocess.TimeoutExpired as error:
                text = (error.stdout or b'').decode(errors='replace')+'\nINCOMPLETE: timeout\n'
                code = -1
        log = output/(name+'.log');log.write_text(text)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',text)
        passed = (code==0 and 'No error has been found' in text) if expected is None else (
            code==12 and f'Invariant {expected} is violated' in text)
        result = dict(case=name,expected_invariant=expected,passed=passed,exit_code=code,
                      counts=dict(zip(['generated','distinct','queued'],[int(n.replace(',','')) for n in counts.groups()])) if counts else None,
                      log_sha256=sha(log))
        results.append(result);print(json.dumps(result),flush=True)
        if not passed:print(text[-5000:],flush=True)
    after={p.name:sha(p) for p in sources}
    report=dict(passed=before==after and all(r['passed'] for r in results),source_sha256=after,
                source_unchanged=before==after,jar_sha256=sha(JAR),results=results)
    (output/('source-subset-checks.json' if sys.argv[1:] else 'source-checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if report['passed'] else 1


if __name__=='__main__':
    raise SystemExit(main())
