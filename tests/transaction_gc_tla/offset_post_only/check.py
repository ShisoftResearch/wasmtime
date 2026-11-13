#!/usr/bin/env python3
"""Outside-repository, finite phase-2 obligations; never runs Cargo or writes repo.
Post-only acceptance uses actual nominated LP outcomes, with no PreProtocol.
Witness configs include all safety invariants. Negative controls isolate the
exact named invariant. Safe runs must exhaust; exact raw TLC logs are bound.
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
REPO = Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-proof-hoist-2026-11-13')
BASE = 'b0d5b2f6e70e52067d2e4971d36dbd96c8b2e265'
JAR = Path(os.environ.get('TLA_JAR', str(Path.home()/'.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar')))
INPUTS = [
'crates/wasmtime/src/runtime/transaction/region_runtime/atomic_read_witness.rs',
'crates/wasmtime/src/runtime/transaction/region_runtime.rs',
'crates/wasmtime/src/runtime/transaction/concurrency/optimistic_validation.rs',
'crates/wasmtime/src/runtime/transaction/concurrency/lock_based.rs',
'crates/wasmtime/src/runtime/transaction/state/direct_mutator.rs',
'crates/wasmtime/src/runtime/transaction/state/direct_chain_read.rs',
'crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/collective.rs',
'crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/borrowed.rs',
]
SAFETY = {'PostOnly': ['AcceptedHasLinearization','AcceptedValueCorrect','AcceptedAuthorityCorrect','NoEpochResurrection'],
          'Frame': ['ChildIdentityMatches','IdentityCorrect','FrameOwnerBound','FrameLifetime','LiveAdmission',
                    'ParentBorrowProtected','NoInventedPayloadAuthority']}
CASES = {}
def add(name, module, constants, expected):
    kind = 'safe' if expected is None else 'witness' if expected.endswith('Witness') else 'negative'
    invariants = SAFETY[module] + [expected] if kind == 'witness' else [expected] if expected else SAFETY[module]
    CASES[name] = dict(module=module, constants=constants, kind=kind, expected=expected, invariants=invariants)
def post(name, fault='None', change='mixed', witness=2, maximum=10, policy='permissive', decode='value', expected=None):
    add('post_'+name,'PostOnly',dict(Fault=fault,Change=change,InitialWitness=witness,MaxEpoch=maximum,Policy=policy,DecodeKind=decode),expected)
for policy in ['permissive','tracked']:
    for change in ['commit','revoke','unrelated','abort','poison','mixed']:
        post('safe_'+policy+'_'+change,change=change,policy=policy)
post('safe_decoder_error',decode='error')
post('safe_decoder_error_tracked',decode='error',policy='tracked')
post('bad_early_decoder_error',decode='error',fault='EarlyDecodeError',change='commit',expected='AcceptedHasLinearization')
post('witness_certified_decoder_error',decode='error',expected='NoDecodeErrorWitness')
post('safe_no_saved_witness',witness=0)
post('safe_exhaustion',maximum=4)
post('safe_immediate_exhaustion',maximum=2)
post('bad_no_final_check',fault='NoFinalCheck',change='commit',expected='AcceptedHasLinearization')
post('bad_raw_epoch',fault='RawStamp',change='commit',expected='AcceptedHasLinearization')
post('bad_wrong_expected_version',fault='WrongExpectedVersion',change='commit',expected='AcceptedHasLinearization')
post('bad_ignored_cc',fault='IgnoreCC',change='revoke',expected='AcceptedHasLinearization')
post('bad_accept_failed_capture',fault='AcceptCaptureFailure',change='revoke',expected='AcceptedHasLinearization')
post('bad_epoch_ABA',fault='WrapEpoch',change='commit',maximum=4,expected='AcceptedHasLinearization')
post('witness_fast',expected='NoFastWitness')
post('witness_recert',change='unrelated',expected='NoRecertWitness')
post('witness_missing_saved_recert',witness=0,expected='NoRecertWitness')
post('witness_second_recert',change='unrelated',witness=0,expected='NoSecondRecertWitness')
post('witness_change_after_recert',change='revoke',witness=0,expected='NoLateChangeReturnWitness')
post('witness_two_reads',expected='NoTwoReadsWitness')
post('witness_revoked_reject',change='revoke',expected='NoRevokedRejectWitness')
post('witness_pending_reject',change='commit',expected='NoPendingRejectWitness')
post('witness_version_reject',change='commit',expected='NoVersionRejectWitness')
post('witness_closed_gate_reject',change='unrelated',witness=0,expected='NoClosedGateRejectWitness')
post('witness_error',change='revoke',expected='NoErrorWitness')
post('witness_fallback',change='commit',expected='NoFallbackWitness')
def frame(name,fault='None',foreign='none',boundary='poll',operation='identity',encoded=111,expected=None):
    add('frame_'+name,'Frame',dict(Fault=fault,Foreign=foreign,Boundary=boundary,Operation=operation,EncodedIdentity=encoded),expected)
frame('safe_identity')
frame('safe_child',operation='child')
frame('safe_child_mismatched_encoding',operation='child',encoded=999)
frame('bad_child_identity_compare',operation='child',encoded=999,fault='SkipChildIdentity',expected='ChildIdentityMatches')
frame('witness_child_identity_refusal',operation='child',encoded=999,expected='NoRefusalWitness')
for f in ['guard','source','nonce','raw']:
    frame('safe_foreign_'+f,foreign=f)
    frame('bad_adopt_'+f,foreign=f,fault='SkipAdoption',expected='FrameOwnerBound')
for b in ['host','poll','workspace','terminal','abort','source']:
    frame('safe_boundary_'+b,boundary=b)
frame('bad_keep_old_owner',fault='KeepFrame',expected='FrameOwnerBound')
frame('bad_old_generation',fault='KeepFrame',expected='FrameLifetime')
frame('bad_wrong_identity_after_reclaim',fault='KeepFrame',expected='IdentityCorrect')
frame('bad_no_admission',fault='SkipAdmission',expected='LiveAdmission')
frame('bad_insertion_during_callback',fault='InsertDuringMapped',operation='child',expected='ParentBorrowProtected')
frame('witness_identity',expected='NoWarmWitness')
frame('witness_child_without_payload_permission',operation='child',expected='NoChildWitness')
frame('witness_reclaim_resume',expected='NoReclaimResumeWitness')
frame('witness_foreign_refusal',foreign='source',expected='NoRefusalWitness')
frame('witness_two_identities',expected='NoTwiceWitness')
def sha(p): return hashlib.sha256(p.read_bytes()).hexdigest()
def configs():
    for name,c in CASES.items():
        lines=['SPECIFICATION Spec','CONSTANTS']
        for k,v in c['constants'].items(): lines.append(' '+k+' = '+json.dumps(v))
        lines+=['CHECK_DEADLOCK FALSE','INVARIANTS',*[' '+i for i in c['invariants']]]
        (HERE/(name+'.cfg')).write_text('\n'.join(lines)+'\n')
def parse(output,code,c):
    matches=re.findall(r'^([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue\.$',output,re.M)
    counts=dict(zip(['generated','distinct','queued'],[int(v.replace(',','')) for v in matches[0]])) if len(matches)==1 else None
    errors=re.findall(r'^Error: (.+)$',output,re.M)
    finished=bool(re.search(r'^Finished in .+$',output,re.M))
    if c['kind']=='safe':
        passed=code==0 and not errors and counts is not None and counts['queued']==0 and finished and output.count('Model checking completed. No error has been found.')==1
    else:
        passed=code==12 and counts is not None and finished and errors==[f"Invariant {c['expected']} is violated.",'The behavior up to this point is:'] and bool(re.search(r'^State 1: <Initial predicate>',output,re.M))
    return bool(passed),counts,errors
def main():
    selected=sys.argv[1:] or list(CASES)
    if selected==['--list']: print('\n'.join(CASES));return 0
    if any(n not in CASES for n in selected) or len(set(selected))!=len(selected):raise SystemExit('Unknown/duplicate case')
    configs()
    files=[Path(__file__),*sorted(HERE.glob('*.tla')),*sorted(HERE.glob('*.cfg'))]
    before={p.name:sha(p) for p in files}
    inputs={p:sha(REPO/p) for p in INPUTS}
    head=subprocess.check_output(['git','rev-parse','HEAD'],cwd=REPO,text=True).strip()
    jar_before=sha(JAR)
    java=subprocess.run(['java','-version'],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,check=True).stdout.decode()
    results=[];evidence=HERE/'evidence';evidence.mkdir(exist_ok=True)
    for name in selected:
        c=CASES[name]
        with tempfile.TemporaryDirectory(prefix='tlc-',dir=evidence) as states:
            command=['java','-XX:+UseParallelGC','-Xmx1g','-cp',str(JAR),'tlc2.TLC','-workers','1','-metadir',states,'-config',name+'.cfg',c['module']+'.tla']
            try:
                run=subprocess.run(command,cwd=HERE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=90)
                raw,code=run.stdout,run.returncode
            except subprocess.TimeoutExpired as e:
                raw,code=(e.stdout or b'')+b'\nINCOMPLETE timeout\n',-1
        log=evidence/(name+'.log');log.write_bytes(raw)
        passed,counts,errors=parse(raw.decode(errors='replace'),code,c)
        r=dict(case=name,**c,passed=passed,exit_code=code,counts=counts,errors=errors,command=command,log=log.name,log_sha256=sha(log))
        results.append(r);print(json.dumps(dict(case=name,passed=passed,exit=code,counts=counts)),flush=True)
        if not passed:print(raw.decode(errors='replace')[-3200:],flush=True)
    unchanged=before=={p.name:sha(p) for p in files}
    inputs_unchanged=inputs=={p:sha(REPO/p) for p in INPUTS}
    jar_unchanged=jar_before==sha(JAR)
    report=dict(passed=unchanged and inputs_unchanged and jar_unchanged and head==BASE and all(r['passed'] for r in results),full_run=not sys.argv[1:],
        base_commit=BASE,observed_commit=head,source_sha256=before,sources_unchanged=unchanged,production_sha256=inputs,production_inputs_unchanged=inputs_unchanged,
        jar=str(JAR),jar_sha256=jar_before,jar_unchanged=jar_unchanged,java=java,results=results)
    (evidence/('checks.json' if report['full_run'] else 'subset-checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if report['passed'] else 1
if __name__=='__main__':raise SystemExit(main())
