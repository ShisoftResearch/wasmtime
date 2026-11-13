#!/usr/bin/env python3
"""Finite backoff gate; safe exhaustion and exact negative/witness outcomes.
No Cargo, benchmark, production writes, constraints, or fairness assumptions.
"""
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
INVARIANTS = ['CorrectResults', 'DisabledCannotRead', 'FreshContext',
              'StickyBackoff', 'NoBackoffLeak', 'TerminalPreserved', 'EarlyBypass']
def case(name, fault='None', change='commit', policy=True, expected=None):
    CASES[name] = dict(module='Backoff', constants=dict(Fault=fault,
        Change=change, PolicyAcceptsChange=policy), invariants=INVARIANTS,
        expected=expected)
for change in ['commit', 'unrelated', 'pending', 'odd', 'zero', 'revoke']:
    case('safe_'+change, change=change)
case('safe_policy_reject', policy=False)
for fault, inv in [('ReturnRejected','CorrectResults'),
                   ('FallbackStale','CorrectResults'),
                   ('IgnoreDisabled','DisabledCannotRead'),
                   ('ResetBoundary','StickyBackoff'),
                   ('ResetSwitch','StickyBackoff'),
                   ('GlobalBackoff','NoBackoffLeak'),
                   ('RestoreBoundary','FreshContext'),
                   ('RestoreSwitch','FreshContext'),
                   ('ClearTerminal','TerminalPreserved')]:
    case('bad_'+fault, fault=fault, expected=inv)
case('bad_LateEligibility', fault='IgnoreDisabled', expected='EarlyBypass')
for short, inv, change, policy in [
    ('warm','NoWarmWitness','unrelated',True),
    ('fallback','NoFallbackWitness','commit',True),
    ('fallback_error','NoFallbackErrorWitness','revoke',True),
    ('policy_error','NoFallbackErrorWitness','commit',False),
    ('new_transaction','NoNewTxWitness','unrelated',True),
    ('returned_transaction','NoReturnedTxWitness','unrelated',True),
    ('boundary_read','NoBoundaryReadWitness','unrelated',True),
    ('capture','NoCaptureFailureWitness','pending',True),
    ('refresh','NoRefreshFailureWitness','commit',True),
    ('pin','NoPinFailureWitness','commit',True),
    ('cold_pre','NoColdPreFailureWitness','commit',True),
    ('warm_pre','NoWarmPreFailureWitness','commit',True),
    ('cold_post','NoColdPostFailureWitness','commit',True),
    ('warm_post','NoWarmPostFailureWitness','commit',True),
]:
    case('witness_'+short, change=change, policy=policy, expected=inv)

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    selected = sys.argv[1:] or list(CASES)
    if selected == ['--list']:
        print('\n'.join(CASES)); return 0
    if any(n not in CASES for n in selected):
        raise SystemExit('Unknown case')
    for name, c in CASES.items():
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        for k,v in c['constants'].items():
            text += ' '+k+' = '+(str(v).upper() if isinstance(v,bool) else json.dumps(v))+'\n'
        text += 'CHECK_DEADLOCK FALSE\nINVARIANTS\n '
        text += (c['expected'] or '\n '.join(c['invariants']))+'\n'
        (HERE/(name+'.cfg')).write_text(text)
    sources=[Path(__file__),*sorted(HERE.glob('*.tla')),*sorted(HERE.glob('*.cfg'))]
    before={p.name:sha(p) for p in sources}
    out=HERE/'evidence';out.mkdir(exist_ok=True);results=[]
    for name in selected:
        c=CASES[name]
        with tempfile.TemporaryDirectory(prefix='table-backoff-tlc-') as states:
            command=['java','-XX:+UseParallelGC','-Xmx2g','-cp',str(JAR),'tlc2.TLC',
                     '-workers','1','-metadir',states,'-config',name+'.cfg',c['module']+'.tla']
            try:
                run=subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,timeout=120)
                text,code=run.stdout,run.returncode
            except subprocess.TimeoutExpired as e:
                text=e.stdout or b''
                if isinstance(text,bytes):text=text.decode(errors='replace')
                text+='\nINCOMPLETE: timeout is never a pass.\n';code=-1
        log=out/(name+'.log');log.write_text(text)
        m=re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',text)
        counts=dict(zip(['generated','distinct','queued'],[int(x.replace(',','')) for x in m.groups()])) if m else None
        expected=c['expected']
        passed=(code==0 and 'No error has been found' in text and counts is not None
                and counts['queued']==0) if expected is None else (
                code==12 and f'Invariant {expected} is violated' in text)
        result=dict(case=name,module=c['module'],expected=expected,passed=passed,
                    exit_code=code,counts=counts,command=command,log_sha256=sha(log))
        results.append(result);print(json.dumps(result),flush=True)
        if not passed:print(text[-4500:],flush=True)
    after={p.name:sha(p) for p in sources}
    report=dict(passed=before==after and all(r['passed'] for r in results),
        sources_unchanged=before==after,source_sha256=after,
        base_commit='b6f31214376ba6b2b15e6abf98680cd76aee2890',
        jar=str(JAR),jar_sha256=sha(JAR),results=results,
        java=subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT).stdout)
    (out/('subset-checks.json' if sys.argv[1:] else 'checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if report['passed'] else 1


if __name__=='__main__':raise SystemExit(main())
