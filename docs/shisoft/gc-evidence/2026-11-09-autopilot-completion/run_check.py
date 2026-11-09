import os,subprocess,time,json,sys,hashlib
from pathlib import Path
out=Path(__file__).parent
label,mode,pattern=sys.argv[1:4]
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
env=os.environ.copy();env.update(CARGO_NET_OFFLINE='true',CARGO_TARGET_DIR='/home/shisoft/Dropbox/Code/Research/wasmtime/target',CARGO_BUILD_JOBS='4')
cmd=['cargo','test','-p','wasmtime','--lib','--offline','-j4']
if mode=='mvcc':cmd+=['--features','transaction-mvcc']
cmd+=['--']
if pattern:cmd+=[pattern]
cmd+=['--test-threads=4',*sys.argv[4:]]
log=out/(label+'.log');print('START',label,flush=True);start=time.monotonic()
with log.open('x') as f:r=subprocess.run(cmd,cwd=root,env=env,stdout=f,stderr=subprocess.STDOUT)
b=log.read_bytes();record={'label':label,'mode':mode,'command':cmd,'exit_code':r.returncode,'seconds':round(time.monotonic()-start,3),'log':str(log),'log_sha256':hashlib.sha256(b).hexdigest()}
with (out/'runs.jsonl').open('a') as f:f.write(json.dumps(record)+'\n')
print('END',label,'exit',r.returncode,'seconds',record['seconds']);print('\n'.join(b.decode(errors='replace').splitlines()[-65:]));raise SystemExit(r.returncode)
