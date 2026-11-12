#!/usr/bin/env python3
"""Check widening byte ranges and bounded block-fact eviction/revalidation."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
HERE=Path(__file__).resolve().parent
JAR=Path('/home/shisoft/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar')
CASES={
 'cache_safe':('None',0,None),
 'cache_safe_bad_member':('None',2,None),
 'cache_bad_one_certifies_all':('OneCertifiesAll',0,'EveryRequestCovered'),
 'cache_bad_unvalidated_member':('OneCertifiesAll',2,'EveryCopyValid'),
 'cache_witness_widened':('None',0,'NoWidenedRequestWitness'),
 'cache_witness_evict_revisit':('None',0,'NoEvictRevisitWitness'),
 'cache_witness_bad_member':('None',2,'NoBadMemberRejectWitness'),
}
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def main():
 out=HERE/'evidence';out.mkdir(exist_ok=True)
 for name,(fault,bad,expected) in CASES.items():
  (HERE/(name+'.cfg')).write_text('SPECIFICATION Spec\nCONSTANTS\n Fault = '+json.dumps(fault)+f'\n BadBlock = {bad}\nCHECK_DEADLOCK FALSE\nINVARIANTS\n '+(expected or 'EveryRequestCovered\n EveryCopyValid\n CacheBounded')+'\n')
 sources=[HERE/'BlockCache.tla',Path(__file__),*sorted(HERE.glob('cache_*.cfg'))]
 before={p.name:sha(p) for p in sources};results=[]
 for name,(_,_,expected) in CASES.items():
  with tempfile.TemporaryDirectory(prefix='block-cache-tlc-') as states:
   command=['java','-XX:+UseParallelGC','-Xmx1g','-cp',str(JAR),'tlc2.TLC','-workers','1','-metadir',states,'-config',name+'.cfg','BlockCache.tla']
   try:
    run=subprocess.run(command,cwd=HERE,text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=120);text,code=run.stdout,run.returncode
   except subprocess.TimeoutExpired as error:
    text=(error.stdout or b'').decode(errors='replace')+'\nINCOMPLETE: timeout\n';code=-1
  log=out/(name+'.log');log.write_text(text)
  counts=re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',text)
  passed=(code==0 and 'No error has been found' in text) if expected is None else (code==12 and f'Invariant {expected} is violated' in text)
  result=dict(case=name,passed=passed,exit_code=code,expected_invariant=expected,counts=dict(zip(['generated','distinct','queued'],[int(n.replace(',','')) for n in counts.groups()]))if counts else None,log_sha256=sha(log))
  results.append(result);print(json.dumps(result),flush=True)
  if not passed:print(text[-5000:],flush=True)
 after={p.name:sha(p) for p in sources};report=dict(passed=before==after and all(r['passed']for r in results),source_unchanged=before==after,source_sha256=after,jar_sha256=sha(JAR),results=results)
 (out/'cache-checks.json').write_text(json.dumps(report,indent=2)+'\n')
 return 0 if report['passed']else 1
if __name__=='__main__':raise SystemExit(main())
