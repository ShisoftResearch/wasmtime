from pathlib import Path
import subprocess,shlex,tarfile,hashlib,json,importlib.util
HOST='192.168.89.253';REMOTE='/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113'
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-20261113');M=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113-mirror')
assert not M.exists(),'preserve any previous mirror';M.mkdir()
files=['timing-summary','count-summary','hardware-summary','kernel-summary','count-matched-summary','perturbation-summary','profile-summary','frequency-v1/summary.json','frequency-v1/observations.csv','frequency-v1/group-summary.csv','frequency-v1/completion.json','frequency-v1/inputs.json','build-v5/build.json','build-v5/sources.json','snapshot-v1/summary.json','snapshot-v1/observations.csv','snapshot-v1/summary.md','campaign-start.json','campaign-complete.json','perf-configuration.json','verification.json','native-evidence.tar.gz','native-evidence-index.json','archive-verification.json','analysis-complete.json']
p=M/'transfer.tar'
remote_command=shlex.join(['tar','cf','-','-C',REMOTE,*files])
with p.open('wb')as out:r=subprocess.run(['ssh',HOST,remote_command],stdout=out,stderr=subprocess.PIPE)
assert r.returncode==0,r.stderr.decode()
with tarfile.open(p)as tar:tar.extractall(M,filter='data')
v=json.loads((M/'archive-verification.json').read_text());assert v['ok']
def sha(path):return hashlib.sha256(path.read_bytes()).hexdigest()
assert sha(M/'native-evidence.tar.gz')==v['archive_sha256']
spec=importlib.util.spec_from_file_location('optane_evidence_archiver',C/'archive_optane.py');a=importlib.util.module_from_spec(spec);spec.loader.exec_module(a)
ib=(M/'native-evidence-index.json').read_bytes();verified=a.verify_archive(M/'native-evidence.tar.gz',ib,json.loads(ib))
assert verified['archive_sha256']==v['archive_sha256']and verified['verified_files']==v['verified_files']
(M/'local-archive-verification.json').write_text(json.dumps(dict(ok=True,archive_sha256=verified['archive_sha256'],verified_files=verified['verified_files'],gzip_crc_checked=verified['gzip_crc_checked'],server_receipt_sha256=sha(M/'archive-verification.json')),indent=2)+'\n')
p.unlink();print('LOCAL RAW ARCHIVE VERIFIED',verified['verified_files'],flush=True)
