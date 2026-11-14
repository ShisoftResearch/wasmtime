from pathlib import Path
import os,json,hashlib,subprocess,time,shutil
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113');R=C/'src';P=C/'wasm-tools-transaction';O=C/'build-v5';T=C/'target'
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def save(p,v):p.write_text(json.dumps(v,indent=2)+'\n')
def load(p):return json.loads(p.read_text())
d=load(C/'optane-deploy.json')
assert not O.exists();(O/'bin').mkdir(parents=True)
# Only Rust/build inputs; runner scripts/documentation have separate receipt hashes.
sources={}
for prefix in ['crates','cranelift','pulley','winch','src','experiments/transaction-components/offset-read-cost','experiments/transaction-components/offset-read-snapshot']:
 for p in (R/prefix).rglob('*'):
  if p.is_file() and '__pycache__' not in p.parts and p.suffix!='.py':sources[str(p.relative_to(R))]=sha(p)
for name in ['Cargo.toml','Cargo.lock','build.rs']:sources[name]=sha(R/name)
def verify():
 for n,h in sources.items():assert sha(R/n)==h,('source mismatch',n)
verify();save(O/'sources.json',sources)
for name in ['Cargo.toml','Cargo.lock','src/main.rs','fixtures/read.wat']:
 dst=O/'driver-inputs'/name;dst.parent.mkdir(parents=True,exist_ok=True);shutil.copyfile(R/'experiments/transaction-components/offset-read-cost'/name,dst)
env=dict(os.environ,PATH=str(C/'toolchain/bin')+':'+os.environ['PATH'],CARGO_INCREMENTAL='0',CARGO_BUILD_JOBS='16',CARGO_PROFILE_RELEASE_DEBUG='line-tables-only')
for k in ['RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','RUSTC_WRAPPER']:env.pop(k,None)
meta=dict(base_commit=d['source_commit'],parser_commit=d['parser_commit'],sources_path=str(O/'sources.json'),rustc=subprocess.check_output(['rustc','-Vv'],env=env,text=True),cargo=subprocess.check_output(['cargo','-V'],env=env,text=True),target_dir=str(T),source_sha256=sha(O/'sources.json'),build_script_sha256=sha(Path(__file__)),environment={k:env.get(k)for k in ['CARGO_BUILD_JOBS','CARGO_INCREMENTAL','CARGO_PROFILE_RELEASE_DEBUG','RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS','RUSTC_WRAPPER']},artifacts=[],complete=False)
assert '5db7f4be8' in meta['rustc'],meta['rustc'];save(O/'build.json',meta)
variants=[(address,vis,mode)for mode in ['bare','observe']for address in ['offset','table']for vis in ['single','mvcc']]+[(a,'single','kernels')for a in ['offset','table']]
for address,vis,mode in variants:
 verify();features=[address]+(['mvcc']if vis=='mvcc'else[])+([mode]if mode!='bare'else[]);label='-'.join([address,vis,mode])
 cmd=['cargo','build','--release','--locked','--no-default-features','--manifest-path',str(R/'experiments/transaction-components/offset-read-cost/Cargo.toml'),'--target-dir',str(T),'--features',','.join(features)]
 print('BUILD',label,flush=True);t=time.monotonic()
 with(O/(label+'.log')).open('wb')as log:r=subprocess.run(cmd,cwd=R,env=env,stdout=log,stderr=subprocess.STDOUT)
 assert r.returncode==0,(label,(O/(label+'.log')).read_text()[-6000:]);verify()
 binary=O/'bin'/label;shutil.copy2(T/'release/wasmtime-offset-read-cost',binary)
 meta['artifacts'].append(dict(label=label,addressing=address,visibility=vis,mode=mode,features=features,command=cmd,elapsed_seconds=time.monotonic()-t,binary=str(binary),binary_sha256=sha(binary),log_sha256=sha(O/(label+'.log'))));save(O/'build.json',meta)
 print('DONE',label,flush=True)
# Compile the protected snapshot supplement using its frozen standalone lock.
S=C/'snapshot-v1';S.mkdir(exist_ok=False);B=S/'build-v2';B.mkdir();art={}
for observe in [False,True]:
 label='observe'if observe else'bare';cmd=['cargo','build','--release','--locked','--manifest-path',str(R/'experiments/transaction-components/offset-read-snapshot/Cargo.toml'),'--target-dir',str(T)]+(['--features','observe']if observe else[])
 print('BUILD snapshot',label,flush=True)
 with(B/(label+'.log')).open('wb')as log:r=subprocess.run(cmd,cwd=R,env=env,stdout=log,stderr=subprocess.STDOUT)
 assert r.returncode==0,(label,(B/(label+'.log')).read_text()[-6000:]);verify()
 binary=B/('snapshot-'+label);shutil.copy2(T/'release/wasmtime-offset-read-snapshot',binary);art[label]=dict(binary=str(binary),sha256=sha(binary),command=cmd,log_sha256=sha(B/(label+'.log')))
 save(B/'build.json',art)
meta['complete']=True;meta['snapshot_build']=art;save(O/'build.json',meta);print('COMPLETE 12 native binaries',flush=True)
