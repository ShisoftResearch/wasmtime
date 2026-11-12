#!/usr/bin/env python3
"""Bounded geometry-only sidecar; does not modify/run ReadScope or runtime code.

Run: python3 geometry_check.py [geometry_case ...]
Requires Java 25 and tla2tools.jar; TLA_JAR overrides the supplied cache path.
Only the complete run writes evidence/geometry_checks.json. A subset writes
geometry_subset_checks.json. Every case retains a raw geometry_*.log. A safe
case must finish exhaustively (exit 0, success text, zero queued states);
negative controls/witnesses require exit 12 and their EXACT invariant violation.
Timeouts and parser/tool errors NEVER count as passing negative controls.

Geometry.tla uses two regions, two possible backend instances, two runtime IDs,
capacity 2 -> 4, and at most two User+lease sessions, each copying prefix [0,1)
then target [RequestStart,RequestEnd). A fixed metadata/data-layout offset is
separate from the virtual mapping token, which may change during remapping.
Header publication follows capacity remapping. Scalar session limits may refresh
from a published header when the COMPLETE requested extent exceeds the sampled
bound. No raw pointer is retained across callbacks: each reacquires the current
source mapping under a byte/RW-lock abstraction. Descriptor cache keys include
both backend and runtime identity; owner and incarnation deliberately stay equal
across replacement, exposing owner-only/source-adapter validation errors.

DecisionExact checks copied iff the CURRENT requested backend's published,
supported layout contains the full range. CopiedOnlyPublished additionally
requires legality; source/backend/runtime and validated extent are independent
invariants. LegalPublishedTargetAccepted is a per-completed-decision progress
oracle (a safety property), NOT a fairness/eventual-progress/termination proof.

Only supported growth policy, geometry refresh, callback mapping selection,
and descriptor source binding are modeled. User/lease stability and atomic
mapping lock acquisition are assumptions supplied by the parent ReadScope work.
No object CRC/extent authority, physical-generation proof, post-lease block
span validation, actual File/DAX metadata bytes, Rust memory order, real mmap,
lease implementation, relocation algorithm, crash consistency/durability,
performance, or runtime implementation is proved. 'Published' is the model's
accepted authoritative header boundary, not a storage flush/crash theorem.
Metadata-table relocation is explicitly unsupported and rejected, never treated
as an ordinary growth operation. The relocation mutant removes that restriction.
The two-region/all-scenarios safe case explores bounded interleavings only.
No constraints/symmetry/fairness reduction are used; terminal/blocked states
intentionally disable deadlock checking. Witnesses establish reachability only.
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
INVARIANTS = ['GeometryPublishedAfterMapping', 'MetadataBaseFixed',
              'CopiedOnlyPublished', 'CompleteExtent', 'CurrentBackendSource',
              'CurrentRuntimeSource', 'CurrentMappingUnderLock', 'DecisionExact',
              'LegalPublishedTargetAccepted']
# fault, scenario, scopes, region, start, end, follow gate, expected invariant
CASES = {
 'geometry_safe_growth': ('None','growth',1,1,1,3,'any',None),
 'geometry_safe_two_regions': ('None','growth',1,2,1,3,'any',None),
 'geometry_safe_backend_binding': ('None','backend',2,2,0,1,'any',None),
 'geometry_safe_runtime_binding': ('None','runtime',2,2,0,1,'any',None),
 'geometry_safe_relocation_rejected': ('None','relocation',1,2,0,1,'any',None),
 'geometry_safe_reject_extent': ('None','growth',1,2,1,5,'published',None),
 'geometry_safe_combined': ('None','all',2,2,1,3,'any',None),
 'geometry_bad_unpublished_capacity': ('MappedCapacity','growth',1,2,1,3,'mapped','CopiedOnlyPublished'),
 'geometry_bad_stale_geometry': ('StaleGeometry','growth',1,2,1,3,'published','LegalPublishedTargetAccepted'),
 'geometry_bad_start_only_extent': ('StartOnly','growth',1,2,1,3,'published','CompleteExtent'),
 'geometry_bad_metadata_relocation': ('AllowMetadataRelocation','relocation',1,2,0,1,'any','MetadataBaseFixed'),
 'geometry_bad_sameowner_backend': ('OwnerOnlyAdapter','backend',2,2,0,1,'any','CurrentBackendSource'),
 'geometry_bad_runtime_binding': ('BackendOnlyAdapter','runtime',2,2,0,1,'any','CurrentRuntimeSource'),
 'geometry_bad_publish_first': ('PublishBeforeMap','growth',1,2,1,3,'any','GeometryPublishedAfterMapping'),
 'geometry_witness_growth_refresh': ('None','growth',1,2,1,3,'published','NoGrowthRefreshWitness'),
 'geometry_witness_pending_prefix': ('None','growth',1,1,1,3,'any','NoPendingPrefixWitness'),
 'geometry_witness_current_mapping': ('None','growth',1,1,1,3,'any','NoCurrentMapWitness'),
 'geometry_witness_backend_rebind': ('None','backend',2,2,0,1,'any','NoBackendRebindWitness'),
 'geometry_witness_runtime_rebind': ('None','runtime',2,2,0,1,'any','NoRuntimeRebindWitness'),
 'geometry_witness_rejected_extent': ('None','growth',1,2,1,5,'published','NoRejectedExtentWitness'),
 'geometry_witness_rejected_relocation': ('None','relocation',1,2,0,1,'any','NoRejectedRelocationWitness'),
 'geometry_witness_two_regions': ('None','growth',1,2,1,3,'published','NoTwoRegionCopyWitness'),
}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def write_configs():
    for name,(fault,scenario,scopes,region,start,end,follow,expect) in CASES.items():
        constants = {'Fault':fault, 'Scenario':scenario, 'MaxScopes':scopes,
                     'TargetRegion':region, 'RequestStart':start, 'RequestEnd':end,
                     'FollowWhen':follow}
        text = 'SPECIFICATION Spec\nCONSTANTS\n'
        text += ''.join(' '+key+' = '+json.dumps(value)+'\n' for key,value in constants.items())
        text += 'CHECK_DEADLOCK FALSE\nINVARIANTS\n '+'\n '.join(INVARIANTS if expect is None else [expect])+'\n'
        (HERE/(name+'.cfg')).write_text(text)

def source_hashes():
    paths = [HERE/'Geometry.tla', HERE/'geometry_check.py', *sorted(HERE.glob('geometry_*.cfg'))]
    return {p.name:sha(p) for p in paths}

def main():
    selected = sys.argv[1:] or list(CASES)
    if any(name not in CASES for name in selected):
        raise SystemExit('Unknown geometry case; no checks run.')
    write_configs()
    sources_before = source_hashes()
    evidence = HERE/'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for name in selected:
        expect = CASES[name][-1]
        with tempfile.TemporaryDirectory(prefix='offset-geometry-tlc-') as tmp:
            command = ['java','-XX:+UseParallelGC','-Xmx2g','-cp',str(JAR),'tlc2.TLC',
                       '-workers','1','-metadir',tmp,'-config',name+'.cfg','Geometry.tla']
            try:
                run = subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT,timeout=180)
                output,code = run.stdout,run.returncode
            except subprocess.TimeoutExpired as error:
                output = error.stdout or b''
                if isinstance(output,bytes): output = output.decode(errors='replace')
                output += '\nRUNNER TIMEOUT: incomplete search, NOT a passing check.\n'
                code = -1
        log = evidence/(name+'.log')
        log.write_text(output)
        found = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',output)
        counts = dict(zip(['generated','distinct','queued'],
                      [int(v.replace(',','')) for v in found.groups()])) if found else None
        passed = (code == 0 and 'No error has been found' in output and counts is not None
                  and counts['queued'] == 0) if expect is None else (
                  code == 12 and f'Invariant {expect} is violated' in output and counts is not None)
        result = {'case':name, 'kind':'safe' if expect is None else ('witness' if '_witness_' in name else 'negative'),
                  'expected_invariant':expect, 'exit_code':code, 'passed':passed,
                  'counts':counts, 'log_sha256':sha(log)}
        results.append(result)
        print(json.dumps(result),flush=True)
        if not passed: print(output[-5000:],flush=True)
    sources_after = source_hashes()
    passed = sources_before == sources_after and all(r['passed'] for r in results)
    report = {'passed':passed,'sources_unchanged':sources_before==sources_after,
              'source_sha256':sources_after,'jar':str(JAR),'jar_sha256':sha(JAR),
              'java':subprocess.run(['java','-version'],text=True,stdout=subprocess.PIPE,
                                    stderr=subprocess.STDOUT).stdout,'results':results}
    destination = evidence/('geometry_subset_checks.json' if sys.argv[1:] else 'geometry_checks.json')
    destination.write_text(json.dumps(report,indent=2)+'\n')
    print(json.dumps({'passed':passed,'checks':len(results),'sources_unchanged':sources_before==sources_after}),flush=True)
    return 0 if passed else 1

if __name__ == '__main__':
    raise SystemExit(main())
