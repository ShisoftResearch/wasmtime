#!/usr/bin/env python3
"""CXL domain model checks; all execution state and evidence outside the repo."""
import argparse,hashlib,json,pathlib,re,shutil,subprocess,tempfile,time
ROOT=pathlib.Path(__file__).resolve().parent
SHA='936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88'
p=argparse.ArgumentParser();p.add_argument('--output',type=pathlib.Path);p.add_argument('--jar',type=pathlib.Path,default=pathlib.Path('/home/shisoft/.cache/wasmtime-gc-tlc/relocation-packing-2026-11-09/tla2tools.jar'));args=p.parse_args()
jar=args.jar.resolve();assert hashlib.sha256(jar.read_bytes()).hexdigest()==SHA
cache=pathlib.Path.home()/'.cache/wasmtime-cxl-failures/tlc';cache.mkdir(parents=True,exist_ok=True)
output=args.output.resolve() if args.output else pathlib.Path(tempfile.mkdtemp(prefix='cxldomain-masks-evidence-',dir=cache))
if output.is_relative_to(ROOT.parents[2]):p.error('evidence output must be outside the repository')
output.mkdir(parents=True,exist_ok=True);print('Evidence: '+str(output),flush=True)
CASES=[('safe', 'none', True, True, None), ('bad-word-counter', 'wordCounter', True, True, 'FenceComplete'), ('bad-unmasked-nt', 'unmaskedNT', True, True, 'NoUnrequestedPromotion'), ('bad-stale-wb', 'staleWB', True, True, 'NoResurrection'), ('witness-reverse', 'none', True, True, 'NoReverseWitness'), ('witness-stale-wb', 'none', True, True, 'NoStaleWBWitness'), ('witness-cached-neighbor', 'none', True, True, 'NoNeighborWitness')]
results=[]
for name,fault,health,platform,expected in CASES:
 config=ROOT/('cxldomain-masks-'+name+'.cfg');start=time.monotonic()
 with tempfile.TemporaryDirectory(prefix='cxldomain-masks-'+name+'-',dir=cache) as tmp:
  work=pathlib.Path(tmp);shutil.copy2(ROOT/'CxlMasks.tla',work);shutil.copy2(config,work)
  command=['java','-Xmx512m','-Djava.io.tmpdir='+tmp,'-cp',str(jar),'tlc2.TLC','-workers','1','-seed','20261113','-fp','0','-config',config.name,'CxlMasks.tla']
  try:
   proc=subprocess.run(command,cwd=work,capture_output=True,text=True,timeout=45);log=proc.stdout+proc.stderr;code=proc.returncode
  except subprocess.TimeoutExpired as e:
   log=(e.stdout or b'').decode()+(e.stderr or b'').decode();code='timeout'
 (output/(name+'.log')).write_text(log)
 ok=(code==12 and 'Invariant '+expected+' is violated.' in log) if expected else (code==0 and 'Model checking completed. No error has been found.' in log)
 counts=re.findall(r'(\d+) states generated, (\d+) distinct states found, (\d+) states left on queue',log)
 record=dict(case=name,expected=expected,exit=code,passed=ok,seconds=round(time.monotonic()-start,2),states=counts[-1] if counts else None,config_sha256=hashlib.sha256(config.read_bytes()).hexdigest());results.append(record);print(json.dumps(record),flush=True)
(output/'results.json').write_text(json.dumps(dict(jar_sha256=SHA,model_sha256=hashlib.sha256((ROOT/'CxlMasks.tla').read_bytes()).hexdigest(),results=results),indent=2)+'\n')
raise SystemExit(0 if all(r['passed'] for r in results) else 1)
