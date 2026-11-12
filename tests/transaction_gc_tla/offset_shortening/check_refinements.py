#!/usr/bin/env python3
"""Independent certificate-lifecycle and hop-lease/epoch refinement checks."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR','/home/shisoft/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar'))
LIFE_INV = ['UniqueIssuedRank','ProofCoversAuthoritative','ProofDescendant',
            'EdgeBeforeProofForbidden','GateHandoffOnlyLinked','NoRankOnDetachedE','QuarantineBlocksAdmission']
LEASE_INV = ['HeldAlive','OldHeldUntilTarget','TargetBeforeOldRelease','AnchorRetained',
             'TailRetained','LeaseEpochProtected','ProofCoverage','ProofScope',
             'SuffixProofPreserved','AcceptedWritesCurrent','DetachedNoRank']
CASES = {}
def life(name,fault='None',fixture='linear',recoveries=0,expect=None):
    CASES[name] = ('CertificateLifecycle',{'Fault':fault,'Fixture':fixture,'MaxRecoveries':recoveries},expect,LIFE_INV)
def lease(name,fault='None',scenario='lease',direction='forward',expect=None):
    CASES[name] = ('LeaseEpoch',{'Fault':fault,'Scenario':scenario,'Direction':direction},expect,LEASE_INV)
life('life_safe')
life('life_safe_recovery',recoveries=1)
life('life_safe_reject_sibling',fixture='sibling')
life('life_safe_reject_disconnected',fixture='disconnected')
life('life_bad_release_partial',fault='ReleasePartial',expect='GateHandoffOnlyLinked')
life('life_bad_edge_before_proof',fault='EdgeBeforeProof',expect='EdgeBeforeProofForbidden')
life('life_bad_omit_sibling',fault='OmitCoverage',fixture='sibling',expect='ProofCoversAuthoritative')
life('life_bad_omit_disconnected',fault='OmitCoverage',fixture='disconnected',expect='ProofCoversAuthoritative')
for name,inv,rec,fixture in [
 ('same_observed_tail','NoSharedObservedWitness',0,'linear'),
 ('reject_stale_observation','NoStaleRejectWitness',0,'linear'),
 ('provisional_unlinked','NoProvisionalWitness',0,'linear'),
 ('both_installed','NoInstalledWitness',0,'linear'),
 ('quarantine_partial','NoQuarantineWitness',0,'linear'),
 ('recover_partial','NoRecoveredPartialWitness',1,'linear'),
 ('recover_registered','NoRecoveredRegisteredWitness',1,'linear'),
 ('reject_sibling','NoRejectedTopologyWitness',0,'sibling'),
 ('reject_disconnected','NoRejectedTopologyWitness',0,'disconnected')]:
    life('life_witness_'+name,expect=inv,recoveries=rec,fixture=fixture)
lease('lease_safe_forward')
lease('lease_safe_backward',direction='backward')
lease('epoch_safe_forward',scenario='epoch')
lease('epoch_safe_backward',scenario='epoch',direction='backward')
lease('lease_bad_omit_target',fault='OmitTargetLease',expect='TargetBeforeOldRelease')
lease('lease_bad_early_release',fault='EarlyReleaseOld',expect='OldHeldUntilTarget')
lease('lease_bad_skip_generation',fault='SkipGeneration',expect='HeldAlive')
lease('epoch_bad_while_leased',fault='EpochWhileLeased',scenario='epoch',expect='LeaseEpochProtected')
lease('lease_bad_reuse_held',fault='IgnoreReuseLease',expect='HeldAlive')
lease('lease_bad_release_anchor',fault='ReleaseAnchor',expect='AnchorRetained')
lease('lease_bad_release_tail',fault='ReleaseTail',expect='TailRetained')
lease('lease_bad_backward_rank',fault='BackwardRank',direction='backward',expect='AcceptedWritesCurrent')
lease('epoch_bad_stale_write',fault='StaleEpoch',scenario='epoch',expect='AcceptedWritesCurrent')
lease('epoch_bad_drop_suffix',fault='DropSuffix',scenario='epoch',expect='SuffixProofPreserved')
for name,inv,scenario,direction in [
 ('forward_cas','NoForwardCASWitness','lease','forward'),
 ('backward','NoBackwardWitness','lease','backward'),
 ('target_before_release','NoAcquireBeforeReleaseWitness','lease','forward'),
 ('normal_reuse','NoNormalReuseWitness','lease','forward'),
 ('generation_reject','NoGenerationRejectWitness','lease','forward'),
 ('replacement_suffix','NoEpochReplacementWitness','epoch','forward'),
 ('reject_stale','NoStaleRejectedWitness','epoch','forward'),
 ('reject_backward','NoBadBackwardRejectedWitness','lease','backward')]:
    lease('lease_witness_'+name,scenario=scenario,direction=direction,expect=inv)

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()
def main():
    evidence = HERE/'evidence'
    evidence.mkdir(exist_ok=True)
    for name,(module,constants,expect,invariants) in CASES.items():
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        for key,value in constants.items():
            text += ' '+key+' = '+(str(value) if isinstance(value,int) else json.dumps(value))+'\n'
        text += 'CHECK_DEADLOCK FALSE\nINVARIANTS\n '+'\n '.join(invariants if expect is None else [expect])+'\n'
        (HERE/(name+'.cfg')).write_text(text)
    results = []
    for name in (sys.argv[1:] or CASES):
        module,constants,expect,invariants = CASES[name]
        with tempfile.TemporaryDirectory(prefix='offset-certificate-tlc-') as tmp:
            command = ['java','-XX:+UseParallelGC','-Xmx3g','-cp',str(JAR),'tlc2.TLC',
                       '-workers','1','-metadir',tmp,'-config',name+'.cfg',module+'.tla']
            try:
                run = subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT,timeout=240)
                output,code = run.stdout,run.returncode
            except subprocess.TimeoutExpired as error:
                output = error.stdout or b''
                if isinstance(output,bytes): output=output.decode(errors='replace')
                output += '\nRUNNER TIMEOUT: incomplete search, NOT a passing check.\n'
                code = -1
        (evidence/(name+'.log')).write_text(output)
        found = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',output)
        passed = (code == 0 and 'No error has been found' in output) if expect is None else (
            code == 12 and f'Invariant {expect} is violated' in output)
        result = {'case':name,'module':module,'expected_invariant':expect,'exit_code':code,'passed':passed,
                  'counts':dict(zip(['generated','distinct','queued'],[int(x.replace(',','')) for x in found.groups()])) if found else None}
        results.append(result)
        print(json.dumps(result),flush=True)
        if not passed: print(output[-6000:],flush=True)
    sources = [*sorted(HERE.glob('*.tla')),*sorted(HERE.glob('*.cfg')),*sorted(HERE.glob('*.py')),HERE/'README.md']
    report = {'java':subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT).stdout,
              'jar':str(JAR),'jar_sha256':sha(JAR),'source_sha256':{p.name:sha(p) for p in sources},'results':results}
    (evidence/('refinement-checks.json' if not sys.argv[1:] else 'refinement-subset-checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if all(r['passed'] for r in results) else 1
if __name__ == '__main__':
    raise SystemExit(main())
