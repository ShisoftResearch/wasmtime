#!/usr/bin/env python3
"""Bounded metadata protocol checks. All TLC working files live in external cache."""
import hashlib,json,pathlib,re,shutil,subprocess,tempfile,time
ROOT=pathlib.Path(__file__).resolve().parent
JAR=pathlib.Path('/home/shisoft/.cache/wasmtime-gc-tlc/relocation-packing-2026-11-09/tla2tools.jar')
SHA='936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88'
assert hashlib.sha256(JAR.read_bytes()).hexdigest()==SHA
CACHE=pathlib.Path.home()/'.cache/wasmtime-cxl-failures/tlc';CACHE.mkdir(parents=True,exist_ok=True)
CASES=[('fresh', 'none', False, None), ('reuse', 'none', True, None), ('bad-body-fence', 'skipBodyFence', False, 'Identity'), ('bad-free-fence', 'skipFreeFence', True, 'Identity'), ('bad-free-clear', 'clearBodyOnFree', False, 'Identity'), ('bad-generation', 'lostGeneration', True, 'FreeGeneration'), ('bad-publish', 'skipPublishFence', False, 'Publication'), ('bad-free-decode', 'strictFreeDecode', False, 'FreeDecode'), ('witness-publish', 'none', True, 'NoPublishWitness'), ('witness-repeat', 'none', True, 'NoRepeatWitness')]
results=[]
for name,fault,reuse,expected in CASES:
 config=ROOT/('metadata-'+name+'.cfg');start=time.monotonic()
 with tempfile.TemporaryDirectory(prefix='metadata-'+name+'-',dir=CACHE) as tmp:
  work=pathlib.Path(tmp);shutil.copy2(ROOT/'Metadata.tla',work);shutil.copy2(config,work)
  command=['java','-Xmx512m','-Djava.io.tmpdir='+tmp,'-cp',str(JAR),'tlc2.TLC','-workers','1','-seed','20261113','-fp','0','-config',config.name,'Metadata.tla']
  try:
   p=subprocess.run(command,cwd=work,capture_output=True,text=True,timeout=45);log=p.stdout+p.stderr;code=p.returncode
  except subprocess.TimeoutExpired as e:
   log=(e.stdout or b'').decode()+(e.stderr or b'').decode();code='timeout'
 (ROOT/('metadata-'+name+'.log')).write_text(log)
 ok=(code==12 and 'Invariant '+expected+' is violated.' in log) if expected else (code==0 and 'Model checking completed. No error has been found.' in log)
 counts=re.findall(r'(\d+) states generated, (\d+) distinct states found, (\d+) states left on queue',log)
 record=dict(case=name,expected=expected,exit=code,passed=ok,seconds=round(time.monotonic()-start,2),states=counts[-1] if counts else None,config_sha256=hashlib.sha256(config.read_bytes()).hexdigest());results.append(record);print(json.dumps(record),flush=True)
(ROOT/'metadata-results.json').write_text(json.dumps(dict(jar_sha256=SHA,model_sha256=hashlib.sha256((ROOT/'Metadata.tla').read_bytes()).hexdigest(),results=results),indent=2)+'\n')
raise SystemExit(0 if all(r['passed'] for r in results) else 1)
