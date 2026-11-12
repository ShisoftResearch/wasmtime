#!/usr/bin/env python3
"""Exhaustive bounded checks; controls/witnesses require exact invariant failures."""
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
INVARIANTS = ['TypeOK', 'CanonicalImmutable', 'ProofDerived', 'CacheRoutes',
              'TailNotLost', 'SnapshotExact', 'EProtected', 'HopProtected', 'EIndependent']
# fault, crashes, compressions, GC, recovery, invariant, scenario, snapshot
CASES = {
 'safe_core': ('None',0,2,1,'canonical',None,'core','new'),
 'safe_snapshot_old': ('None',0,1,1,'canonical',None,'snapshot','old'),
 'safe_snapshot_new': ('None',0,1,1,'canonical',None,'snapshot','new'),
 'safe_recovery_canonical': ('None',1,0,0,'canonical',None,'recovery','new'),
 'safe_recovery_compressed': ('None',1,0,0,'compressed',None,'recovery','new'),
 'safe_metadata_inputs': ('None',0,0,0,'canonical',None,'inputs','new'),
 'safe_E_view': ('None',0,0,1,'canonical',None,'E','new'),
 'bad_foreign_component': ('BypassComponent',0,0,0,'canonical','CacheRoutes','inputs','new'),
 'bad_backward_cycle': ('Backward',0,0,0,'canonical','CacheRoutes','inputs','new'),
 'bad_null_overwrite': ('NullOverwrite',0,1,0,'canonical','TailNotLost','core','new'),
 'bad_drop_old_predecessor': ('DropOld',0,0,1,'canonical','SnapshotExact','snapshot','old'),
 'bad_trust_saved_cells': ('TrustSaved',1,0,0,'canonical','CacheRoutes','recovery','new'),
 'bad_reuse_E': ('FreeE',0,0,1,'canonical','EProtected','E','new'),
 'bad_reuse_active_hop': ('FreeHop',0,1,1,'canonical','HopProtected','core','new'),
}
for name, inv, crashes, comps, gc, scenario, snapshot in [
 ('old_read','NoOldReadWitness',0,1,0,'snapshot','old'),
 ('new_read','NoNewReadWitness',0,1,0,'snapshot','new'),
 ('repeat','NoRepeatWitness',0,2,0,'core','new'),
 ('append_race','NoRaceWitness',0,1,0,'core','new'),
 ('abort_skip','NoAbortSkipWitness',0,0,0,'snapshot','new'),
 ('pending_skip','NoPendingSkipWitness',0,0,0,'snapshot','new'),
 ('gc','NoGCWitness',0,0,1,'core','new'),
 ('recovery','NoRecoveryWitness',1,0,0,'recovery','new'),
 ('reject_fork','NoRejectedForkWitness',0,0,0,'inputs','new'),
 ('reject_backward','NoRejectedBackWitness',0,0,0,'inputs','new'),
 ('E_after_gc','NoEAfterGCWitness',0,0,1,'E','new')]:
    CASES['witness_'+name] = ('None',crashes,comps,gc,'canonical',inv,scenario,snapshot)

def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()

def config(params):
    fault, crashes, comps, gc, recovery, inv, scenario, snapshot = params
    checks = INVARIANTS if inv is None else [inv]
    return ('SPECIFICATION Spec\nCONSTANTS\n Fault = "'+fault+'"\n'
            f' MaxCrashes = {crashes}\n MaxCompressions = {comps}\n MaxGC = {gc}\n'
            f' RecoveryMode = "{recovery}"\n Scenario = "{scenario}"\n SnapshotKind = "{snapshot}"\nCHECK_DEADLOCK FALSE\nINVARIANTS\n '
            +'\n '.join(checks)+'\n')

def main():
    selected = sys.argv[1:] or list(CASES)
    evidence = HERE/'evidence'
    evidence.mkdir(exist_ok=True)
    for name, params in CASES.items():
        (HERE/(name+'.cfg')).write_text(config(params))
    results = []
    for name in selected:
        expected_inv = CASES[name][5]
        with tempfile.TemporaryDirectory(prefix='offset-shortening-tlc-') as tmp:
            cmd = ['java','-XX:+UseParallelGC','-Xmx3g','-cp',str(JAR),'tlc2.TLC',
                   '-workers','1','-metadir',tmp,'-config',name+'.cfg','OffsetShortening.tla']
            try:
                run = subprocess.run(cmd,cwd=HERE,text=True,stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT,timeout=240)
                output, code = run.stdout, run.returncode
            except subprocess.TimeoutExpired as error:
                output = error.stdout or b''
                if isinstance(output,bytes):
                    output = output.decode(errors='replace')
                output += '\nRUNNER TIMEOUT: incomplete search, NOT a passing check.\n'
                code = -1
        (evidence/(name+'.log')).write_text(output)
        found = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',output)
        passed = (code == 0 and 'No error has been found' in output) if expected_inv is None else (
            code == 12 and f'Invariant {expected_inv} is violated' in output)
        result = {'case':name,'expected_invariant':expected_inv,'exit_code':code,'passed':passed,
                  'counts':dict(zip(['generated','distinct','queued'],
                      [int(x.replace(',','')) for x in found.groups()])) if found else None}
        results.append(result)
        print(json.dumps(result),flush=True)
        if not passed:
            print(output[-5000:],flush=True)
    sources = [HERE/'OffsetShortening.tla',HERE/'check.py',*sorted(HERE.glob('*.cfg'))]
    if (HERE/'README.md').exists():
        sources.append(HERE/'README.md')
    report = {'java':subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,
               stderr=subprocess.STDOUT).stdout,'jar':str(JAR),'jar_sha256':sha(JAR),
              'source_sha256':{p.name:sha(p) for p in sources},'results':results}
    (evidence/('checks.json' if not sys.argv[1:] else 'subset-checks.json')).write_text(json.dumps(report,indent=2)+'\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
