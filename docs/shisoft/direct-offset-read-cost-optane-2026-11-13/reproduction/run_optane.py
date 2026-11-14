from pathlib import Path
import json,os,subprocess,time,tempfile,hashlib,sys,ctypes
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113');R=C/'src';D=R/'experiments/transaction-components/offset-read-cost';S=R/'experiments/transaction-components/offset-read-snapshot'
def save(p,v):p.write_text(json.dumps(v,indent=2)+'\n')
def load(p):return json.loads(p.read_text())
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
assert not (C/'campaign-start.json').exists()
b=load(C/'build-v5/build.json');assert b['complete']and len(b['artifacts'])==10 and len(b['snapshot_build'])==2
# Verify the recorded build process is finished; timing cannot overlap builds.
pid=load(C/'build-pid.json')['pid'];status=Path(f'/proc/{pid}/stat')
assert not status.exists()or status.read_text().split()[2]=='Z','build process still active'
base=Path('/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft');assert base.stat().st_uid==os.getuid()
data=Path(tempfile.mkdtemp(prefix='offset-read-cost-',dir=base))
env=dict(os.environ,WASMTIME_READ_COST_ROOT=str(R),WASMTIME_READ_COST_CACHE=str(C),WASMTIME_READ_COST_BUILD=str(C/'build-v5/build.json'),WASMTIME_READ_COST_DATA=str(data),WASMTIME_READ_COST_CPU='14',WASMTIME_READ_COST_NUMA_NODE='0',WASMTIME_READ_COST_SOURCE_COMMIT=b['base_commit'])
os.environ.update(env);sys.path.insert(0,str(D));import measure
# Independent file-DAX witness at the exact data mount before native cases.
w=data/'placement-witness';w.write_bytes(b'offset-read-cost\n');buf=ctypes.create_string_buffer(256);libc=ctypes.CDLL(None,use_errno=True)
rc=libc.statx(-100,os.fsencode(w),0,0x7ff,ctypes.byref(buf));assert rc==0,ctypes.get_errno()
attributes=int.from_bytes(buf.raw[8:16],'little');mask=int.from_bytes(buf.raw[56:64],'little');assert attributes&0x200000 and mask&0x200000,'not effective file DAX'
metadata=dict(started=time.time(),hostname=subprocess.check_output(['hostname'],text=True).strip(),kernel=subprocess.check_output(['uname','-a'],text=True),lscpu=subprocess.check_output(['lscpu','-J'],text=True),mount=subprocess.check_output(['findmnt','-J','-T',str(data)],text=True),data_base=str(data),statx_witness=dict(file=str(w),attributes=attributes,mask=mask,effective_dax=True),placement=dict(cpu=14,numa_node=0,smt_sibling=Path('/sys/devices/system/cpu/cpu14/topology/thread_siblings_list').read_text().strip(),orchestrator_affinity=sorted(os.sched_getaffinity(0))),compiler=b['rustc'],source_commit=b['base_commit'],runner_sha256=sha(D/'measure.py'),snapshot_runner_sha256=sha(S/'campaign.py'),build_sha256=sha(C/'build-v5/build.json'),backend='Checked FileBacked on Optane XFS fsdax, not native CLWB/SFENCE backend',perf_paranoid=Path('/proc/sys/kernel/perf_event_paranoid').read_text().strip(),governor=Path('/sys/devices/system/cpu/cpu14/cpufreq/scaling_governor').read_text().strip(),no_builds_during_measurements=True)
save(C/'campaign-start.json',metadata)
# Runtime smoke contracts using the same gated NUMA-aware runner as measurements.
smoke=measure.Campaign(C/'smoke-v1',b)
for address in ['offset','table']:
 for vis in ['single','mvcc']:
  for mode in ['bare','observe']:
   label=f'{address}-{vis}-{mode}';kind='counts'if mode=='observe'else'timing'
   for case in ['scalar_precast','scalar_cast','alias','host_alias','round_robin','array_scalar','array_large','own_write','volatile','empty','cold_transactions']:
    smoke.run(kind,label,dict(case=case,iterations=1 if case=='cold_transactions'else 129,calls=2,history=1,parents=16,temperature='first'))
   smoke.run(kind,label,dict(case='scalar_precast',iterations=129,calls=2,history=1,parents=16,phase='recover',temperature='first'))
for address in ['offset','table']:
 for kernel in ['raw_i64','abi_decode','decoded_projection','table_decode']+(['direct_decode']if address=='offset'else[]):smoke.run('kernel',address+'-single-kernels',dict(kernel=kernel,iterations=129,calls=2))
smoke.finish();assert len(smoke.cases)==105
# Ensure all PMEM-backed native smoke images were actually on the witnessed device.
expected_dev=w.stat().st_dev
for f in (C/'smoke-v1/cases').glob('*/receipt.json'):
 r=load(f)
 if r['kind']=='kernel':continue
 assert r['storage_provenance']['files']['log']['st_dev']==expected_dev
print('NATIVE SMOKE COMPLETE 105',flush=True)
def run(cmd,log):
 with log.open('wb')as out:p=subprocess.run(cmd,cwd=R,env=env,stdout=out,stderr=subprocess.STDOUT)
 assert p.returncode==0,(str(log),log.read_text()[-6000:])
for mode in ['pilot','timing','counts','hardware','kernels','perturbation']:
 print('CAMPAIGN',mode,flush=True);run(['python3',str(D/'measure.py'),mode,'--output',str(C/(mode+'-v1'))],C/(mode+'-v1.log'))
# Counts with the exact long scalar cohorts used for endpoint timing.
matched=measure.Campaign(C/'counts-matched-v1',b)
for cohort in [dict(case='scalar_precast',history=64,iterations=65536,calls=16),dict(case='scalar_precast',history=64,iterations=65536,calls=16,phase='recover',temperature='first'),dict(case='scalar_cast',history=64,iterations=32768,calls=8)]:
 for vis in ['single','mvcc']:
  for address in ['offset','table']:matched.run('counts',f'{address}-{vis}-observe',cohort)
matched.finish()
for stage in ['smoke','timing','counts']:
 print('SNAPSHOT',stage,flush=True);run(['python3',str(S/'campaign.py'),str(C/'snapshot-v1'),stage,'--build-dir',str(C/'snapshot-v1/build-v2')],C/('snapshot-'+stage+'.log'))
run(['python3',str(S/'campaign.py'),str(C/'snapshot-v1'),'summary'],C/'snapshot-summary.log')
for mode,folder in [('timing','timing-summary'),('counts','count-summary'),('hardware','hardware-summary'),('kernels','kernel-summary'),('perturbation','perturbation-summary'),('counts-matched','count-matched-summary')]:run(['python3',str(D/'summarize.py'),str(C/(mode+'-v1')),'--output-dir',str(C/folder)],C/(folder+'.log'))
save(C/'campaign-complete.json',dict(ok=True,finished=time.time(),data_base=str(data),main_qualified_cases=723,main_smoke_cases=105,pilot_cases=2,snapshot_cases=182,metadata_sha256=sha(C/'campaign-start.json')))
print('COMPLETE',flush=True)
