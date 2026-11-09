import hashlib,json,re,shlex,subprocess,sys
from pathlib import Path
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
out=Path(__file__).parent
label=sys.argv[1]
log=(out/(label+'.log')).read_text()
binary=Path(re.search(r'Running unittests .*?\(([^\n]+)\)',log).group(1))
depfile=binary.with_suffix('.d')
line=depfile.read_text().splitlines()[0].split(': ',1)[1]
files={}
for name in shlex.split(line):
 p=Path(name);p=p if p.is_absolute() else root/p
 assert p.is_file(),name
 files[name]=hashlib.sha256(p.read_bytes()).hexdigest()
status=subprocess.check_output(['git','status','--porcelain=v1'],cwd=root,text=True)
record={'label':label,'source_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=root,text=True).strip(),'source_status':status,'binary':str(binary),'binary_sha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'depfile':str(depfile),'depfile_sha256':hashlib.sha256(depfile.read_bytes()).hexdigest(),'compiled_input_count':len(files),'compiled_inputs':files,'scope':'Wasmtime lib-test rustc depfile inputs read after execution; workspace/parser dependency build state supplied by serial offline Cargo command and immutable final Rust source window; not a hermetic dependency build proof'}
path=out/(label+'-compiled-sources.json')
path.write_text(json.dumps(record,indent=2)+'\n')
print(label,len(files),'compiled inputs',record['binary_sha256'])
