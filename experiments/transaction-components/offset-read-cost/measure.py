#!/usr/bin/env python3
import argparse,hashlib,json,os,random,shutil,signal,subprocess,sys,time
from pathlib import Path
R=Path(os.environ.get('WASMTIME_READ_COST_ROOT', '/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13'))
C=Path(os.environ.get('WASMTIME_READ_COST_CACHE', '/home/shisoft/.cache/wasmtime-offset-read-cost-20261113'))
D=R/'experiments/transaction-components/offset-read-cost'
sys.path.insert(0,str(D));from validate import validate_native,validate_kernel
# Native placement and persistent data may differ from the result/build disks.
CPU=int(os.environ.get('WASMTIME_READ_COST_CPU','14'))
NUMA_NODE=int(os.environ.get('WASMTIME_READ_COST_NUMA_NODE','0'))
assert CPU>=0 and NUMA_NODE>=0,'CPU and NUMA node must be nonnegative'
DATA=Path(os.environ['WASMTIME_READ_COST_DATA']).expanduser().resolve() if 'WASMTIME_READ_COST_DATA' in os.environ else None
BUILD=Path(os.environ.get('WASMTIME_READ_COST_BUILD',str(C/'build-v5/build.json'))).expanduser().resolve()
def placed(args):return ['numactl','--all',f'--physcpubind={CPU}',f'--membind={NUMA_NODE}',*args]
def data_path(campaign,name):return DATA/campaign.name/name if DATA is not None else campaign/'stores'/name
def optional_text(path):
 try:return Path(path).read_text().strip()
 except (FileNotFoundError,PermissionError):return None
def placement(pid,folder,stem):
 status=Path(f'/proc/{pid}/status').read_text();maps=Path(f'/proc/{pid}/numa_maps').read_text()
 (folder/(stem+'.status')).write_text(status);(folder/(stem+'.numa_maps')).write_text(maps)
 fields=dict(line.split(':',1) for line in status.splitlines() if ':' in line)
 actual=fields['Cpus_allowed_list'].strip();assert actual==str(CPU),('native CPU affinity',actual,CPU)
 policies=sorted({line.split()[1] for line in maps.splitlines() if len(line.split())>=2})
 assert f'bind:{NUMA_NODE}' in policies,('native membind policy not observed',policies,NUMA_NODE)
 assert all(p==f'bind:{NUMA_NODE}' for p in policies if p.startswith('bind:')),('foreign membind policy',policies)
 return dict(pid=pid,cpu_affinity=actual,mems_allowed_list=fields['Mems_allowed_list'].strip(),
  numa_policies=policies,membind_policy_observed=True,status_sha256=sha(folder/(stem+'.status')),
  numa_maps_sha256=sha(folder/(stem+'.numa_maps')))
def storage_provenance(data):
 # st_dev identifies the filesystem device; it does not establish DAX or CLWB.
 result=dict(data_dir=str(data),statx_dax=None,statx_dax_status='not queried; independent backend witness required',files={})
 for name,path in [('data_dir',data),('log',data/'log'),('memory',data/'memory')]:
  if path.exists():
   st=path.stat();result['files'][name]=dict(st_dev=st.st_dev,dev_major=os.major(st.st_dev),dev_minor=os.minor(st.st_dev),
    inode=st.st_ino,size=st.st_size,allocated_bytes=st.st_blocks*512)
 return result
def run_gated(command,folder,stem,ready,go,jit=False):
 actual=None;code=None;error=None;started=time.time()
 stderr=folder/('stderr.log' if stem=='stdout' else stem+'.stderr')
 with (folder/(stem+'.json')).open('wb') as out,stderr.open('wb') as err:
  proc=subprocess.Popen(command,cwd=R,stdout=out,stderr=err,start_new_session=True)
  try:
   deadline=time.monotonic()+60;ready_data=None
   while time.monotonic()<deadline:
    if ready.exists():
     try:ready_data=load(ready)
     except json.JSONDecodeError:pass
     if ready_data is not None:break
    if proc.poll() is not None:break
    time.sleep(.01)
   if ready_data is None:
    raise RuntimeError(('no complete ready JSON',command,(folder/(stem+'.json')).read_text(),stderr.read_text()))
   pid=ready_data['pid'];assert type(pid) is int and pid>0,'invalid ready PID'
   actual=placement(pid,folder,stem+'-placement')
   if jit:capture_jit(ready_data,folder)
   go.write_text('go\n');code=proc.wait(timeout=90)
  except BaseException as exception:
   error=str(exception)
   try:os.killpg(proc.pid,signal.SIGKILL)
   except ProcessLookupError:pass
   code=proc.wait();raise
  finally:
   save(folder/(stem+'-run.json'),dict(command=command,requested_cpu=CPU,requested_numa_node=NUMA_NODE,
    actual=actual,exit_code=code,error=error,started=started,finished=time.time()))
 return code,actual
EVENTS={'core':'{cycles:u,instructions:u,branches:u,branch-misses:u},task-clock,context-switches,cpu-migrations,page-faults',
 'memory':'{cycles:u,L1-dcache-loads:u,L1-dcache-load-misses:u,dTLB-load-misses:u}',
 'cache':'{cycles:u,cache-references:u,cache-misses:u}'}
def sha(p):return hashlib.sha256(Path(p).read_bytes()).hexdigest()
def save(p,v):p.parent.mkdir(parents=True,exist_ok=True);p.write_text(json.dumps(v,indent=2)+'\n')
def load(p):return json.loads(p.read_text())
def host():
 return dict(time=time.time(),load=Path('/proc/loadavg').read_text(),cpu_stat=Path('/proc/stat').read_text(),
  cpu_frequency_khz=optional_text(f'/sys/devices/system/cpu/cpu{CPU}/cpufreq/scaling_cur_freq'))
def stat_parse(p):
 result={}
 for line in p.read_text().splitlines():
  parts=line.split(';')
  if len(parts)<5:continue
  value,unit,event,runtime,pcnt=parts[:5]
  if not event or event in result:continue
  def num(v):
   try:return float(v)
   except ValueError:return None
  result[event]={'value':num(value),'unit':unit,'runtime':num(runtime),'pcnt_running':num(pcnt),'raw':line}
 return result

def capture_jit(raw,folder):
 pid=int(raw['pid']);mp=Path(f'/tmp/perf-{pid}.map')
 if not mp.exists():return []
 text=mp.read_text();(folder/'jit.map').write_text(text);captures=[]
 try:
  with open(f'/proc/{pid}/mem','rb',buffering=0) as mem:
   for i,line in enumerate(text.splitlines()):
    address,length,name=line.split(maxsplit=2);start=int(address,16);size=int(length,16)
    if size>1000000:continue
    mem.seek(start);code=mem.read(size);file=folder/f'jit-{i:03d}.bin';file.write_bytes(code)
    cmd=['objdump','-D','-b','binary','-m','i386:x86-64',f'--adjust-vma={start}',str(file)]
    (folder/f'jit-{i:03d}.asm').write_bytes(subprocess.check_output(cmd,stderr=subprocess.STDOUT))
    captures.append(dict(address=start,length=size,name=name,file=file.name,sha256=sha(file)))
 except (OSError,ValueError) as e:
  save(folder/'jit-capture-error.json',dict(error=str(e)));return captures
 save(folder/'jit-capture.json',captures);return captures

class Campaign:
 def __init__(self,path,build):
  self.path=path.resolve();path=self.path;path.mkdir(parents=True,exist_ok=False);self.build=build;self.cases=[];self.index=0
  self.artifacts={r['label']:r for r in build['artifacts']}
  self.sources_path=Path(os.environ.get('WASMTIME_READ_COST_SOURCES',build.get('sources_path',str(BUILD.parent/'sources.json')))).expanduser().resolve()
  self.sources={n:v for n,v in load(self.sources_path).items() if Path(n).suffix not in {'.py','.md'}}
  self.data_base=DATA/path.name if DATA is not None else path/'stores';self.data_base.mkdir(parents=True,exist_ok=True)
  save(path/'host.json',dict(before=host(),cpu=CPU,numa_node=NUMA_NODE,data_base=str(self.data_base),cpuinfo=Path('/proc/cpuinfo').read_text(),
   platform=subprocess.check_output(['uname','-a'],text=True),perf_version=subprocess.check_output(['perf','--version'],text=True),
   filesystem=subprocess.check_output(['findmnt','-J','-T',str(path)],text=True),
   data_filesystem=subprocess.check_output(['findmnt','-J','-T',str(self.data_base)],text=True),
   governor=optional_text(f'/sys/devices/system/cpu/cpu{CPU}/cpufreq/scaling_governor'),
   limits='File-backed storage at recorded data_base; no page-cache eviction; one CC/collector policy. Mount metadata alone does not establish persistence hardware or page residency.'))
  shutil.copyfile(__file__,path/'runner.py')
  source_commit=os.environ.get('WASMTIME_READ_COST_SOURCE_COMMIT') or build.get('base_commit')
  assert isinstance(source_commit,str) and source_commit,'set WASMTIME_READ_COST_SOURCE_COMMIT or build.base_commit (git archives have no HEAD)'
  save(path/'inputs.json',dict(build_path=str(BUILD),build_sha256=sha(BUILD),script_sha256=sha(__file__),sources_path=str(self.sources_path),source_sha256=sha(self.sources_path),
    validator_sha256=sha(D/'validate.py'),source_inventory_excluded_suffixes=['.py','.md'],source_commit=source_commit))
 def check_sources(self):
  assert all(sha(R/n)==v for n,v in self.sources.items()),'compiled source changed'
 def run(self,kind,label,cohort,rep=1,group=None,sampling='flat'):
  self.check_sources();self.index+=1
  name=f'{self.index:04d}-{kind}-{label}-{cohort.get("case",cohort.get("kernel"))}-{rep}'
  if group:name+='-'+group
  if kind=='profile':name+='-'+sampling
  folder=self.path/'cases'/name;folder.mkdir(parents=True)
  data=data_path(self.path,name);data.parent.mkdir(parents=True,exist_ok=True)
  assert not data.exists(),('data case path already exists; use a unique data base',str(data))
  art=self.artifacts[label];binary=Path(art['binary']);assert sha(binary)==art['binary_sha256']
  args=[str(binary)]
  if 'kernel' in cohort:
   args+=['--kernel',cohort['kernel']]
  else:
   args+=['--data-dir',str(data),'--case',cohort['case'],'--history',str(cohort.get('history',0)),
    '--parents',str(cohort.get('parents',16)),'--temperature',cohort.get('temperature','warm'),'--jit-perf','true',
    '--phase',cohort.get('phase','fresh'),'--large-elements',str(cohort.get('large_elements',262144))]
   if cohort['case']=='host_alias':args+=['--host-old-alias','true']
  args+=['--iterations',str(cohort['iterations'])]
  if kind in ['profile','stat']:
   args+=['--duration-ms',str(cohort.get('duration_ms',1500)),'--batch-calls',str(cohort.get('batch_calls',4))]
  else:args+=['--calls',str(cohort.get('calls',1))]
  prepare_evidence=None
  if cohort.get('phase')=='recover':
   prep=[str(binary),'--data-dir',str(data),'--case','scalar_precast','--history',str(cohort.get('history',0)),
    '--parents',str(cohort.get('parents',16)),'--iterations','1','--calls','1','--temperature','first','--jit-perf','false']
   prep_ready=folder/'prepare-ready.json';prep_go=folder/'prepare-go'
   prep+=['--ready-file',str(prep_ready),'--go-file',str(prep_go)]
   prep_command=placed(prep)
   prep_code,prep_actual=run_gated(prep_command,folder,'prepare',prep_ready,prep_go)
   prepare_evidence=dict(command=prep_command,exit_code=prep_code,requested_cpu=CPU,requested_numa_node=NUMA_NODE,
    actual=prep_actual,stdout_sha256=sha(folder/'prepare.json'),stderr_sha256=sha(folder/'prepare.stderr'))
   save(folder/'prepare-receipt.json',prepare_evidence)
   assert prep_code==0,(name,'prepare',(folder/'prepare.json').read_text())
  ready=folder/'ready.json';go=folder/'go'
  args+=['--ready-file',str(ready),'--go-file',str(go)]
  command=placed(args)
  if kind in ['stat','profile']:
   ctl=folder/'control.fifo';ack=folder/'ack.fifo';os.mkfifo(ctl);os.mkfifo(ack)
   args+=['--perf-control',str(ctl),'--perf-ack',str(ack)]
   prefix=['perf','stat','-x',';','-o',str(folder/'perf-stat.csv'),'-e',EVENTS[group]] if kind=='stat' else [
     'perf','record','-q','-N','-o',str(folder/'perf.data'),'-e','cycles:u','-c','2000003','--sample-cpu','-T']
   if kind=='profile' and sampling=='stack':prefix+=['--user-callchains','--call-graph','dwarf,8192']
   prefix+=['-D','-1','--control',f'fifo:{ctl},{ack}','--']
   command=[*prefix,*placed(args)]
  before=host();started=time.monotonic()
  # Every native mode (including prepare and kernels) is gated for placement
  # evidence. Perf's wrapper PID is not the guest PID; ready supplies the latter.
  code,actual=run_gated(command,folder,'stdout',ready,go,jit=kind in ['stat','profile'])
  elapsed=time.monotonic()-started
  receipt=dict(kind=kind,variant=label,cohort=cohort,repetition=rep,group=group,sampling=sampling,command=command,
    requested_cpu=CPU,requested_numa_node=NUMA_NODE,actual_cpu_affinity=actual['cpu_affinity'],placement=actual,
    data_dir=str(data),storage_provenance=storage_provenance(data),prepare=prepare_evidence,
    binary_sha256=sha(binary),binary_path=str(binary),exit_code=code,process_wall_seconds=elapsed,before=before,after=host(),
    stdout_sha256=sha(folder/'stdout.json'),stderr_sha256=sha(folder/'stderr.log'),validated=False)
  save(folder/'receipt.json',receipt)
  assert code==0,(name,(folder/'stdout.json').read_text(),(folder/'stderr.log').read_text())
  raw=load(folder/'stdout.json')
  row=validate_kernel(raw,cohort['kernel'],cohort['iterations'],None if kind in ['profile','stat'] else cohort.get('calls',1)) if 'kernel'in cohort else validate_native(
    raw,art['addressing'],art['visibility'],cohort['case'],cohort['iterations'],None if kind in ['stat','profile'] else cohort.get('calls',1))
  if kind=='stat':
   counters=stat_parse(folder/'perf-stat.csv');assert counters,'no perf counters'
   receipt['perf_stat']=counters;receipt['perf_stat_sha256']=sha(folder/'perf-stat.csv')
   assert all(e['value'] is not None and e['pcnt_running']==100.0 for e in counters.values()),(name,'counter availability',counters)
   for event,key in [('cycles:u','cycles'),('instructions:u','instructions'),('branches:u','branches'),('branch-misses:u','branch_misses')]:
    if event in counters:row[key]=counters[event]['value']
  if kind=='profile':
   # Flat leaf samples retain raw symbols/IPs. Source-line decoding is offline;
   # perf 6.8 can hang in addr2line on these Rust binaries. Stacks remain separate.
   script=['perf','script','-i',str(folder/'perf.data'),'-F','period,ip,sym,symoff,dso,dsoff,misc','--no-inline','-G']
   with (folder/'samples.txt').open('wb') as out,(folder/'perf-script.stderr').open('wb') as err:
    sr=subprocess.run(script,stdout=out,stderr=err,timeout=120)
   assert sr.returncode==0,(name,'perf script')
   receipt['samples_sha256']=sha(folder/'samples.txt');receipt['perf_data_sha256']=sha(folder/'perf.data')
   if sampling=='stack':
    with (folder/'stacks.txt').open('wb') as out,(folder/'stacks.stderr').open('wb') as err:
     sr=subprocess.run(script[:-1],stdout=out,stderr=err,timeout=120)
    assert sr.returncode==0,(name,'stack script')
    receipt['stacks_sha256']=sha(folder/'stacks.txt')
   import re,collections
   records=collections.Counter();meta=[]
   dump=subprocess.Popen(['perf','script','-D','-i',str(folder/'perf.data')],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
   for line in dump.stdout:
    found=re.search(r'PERF_RECORD_([A-Z_]+)',line)
    if found:
     records[found[1]]+=1
     if found[1] in ['THROTTLE','UNTHROTTLE','LOST','LOST_SAMPLES']:meta.append(line)
   dump.stdout.close();dump_err=dump.stderr.read();dump_code=dump.wait()
   (folder/'record-meta.log').write_text(''.join(meta));(folder/'record-dump.stderr').write_text(dump_err)
   assert dump_code==0,(name,'raw record dump')
   receipt['perf_record_counts']=dict(records)
   assert not any(records[k] for k in ['THROTTLE','UNTHROTTLE','LOST','LOST_SAMPLES']),(name,'lost/throttled samples',dict(records))

   # Preserve explicit lost-event records independently of source attribution.
   p=subprocess.run(['perf','script','-i',str(folder/'perf.data'),'--show-lost-events','-F','event'],stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=60)
   (folder/'event-stream.txt').write_bytes(p.stdout);(folder/'event-stream.stderr').write_bytes(p.stderr)
  receipt['driver']=row;receipt['validated']=True;save(folder/'receipt.json',receipt)
  self.cases.append(str(folder.relative_to(self.path)))
  save(self.path/'progress.json',dict(cases=self.cases,completed=len(self.cases)))
  if data.exists():shutil.rmtree(data)
  print(name,'PASS',round(row['ns_per_iteration'],3),'ns/iteration',flush=True)
  return row
 def finish(self):
  self.check_sources();save(self.path/'completion.json',dict(ok=True,cases=self.cases,count=len(self.cases),after=host()))

def cohorts():
 c=[]
 for h in [0,1,8,64]:c.append(dict(case='scalar_precast',history=h,iterations=65536,calls=16))
 c += [dict(case='scalar_cast',history=h,iterations=32768,calls=8) for h in [0,64]]
 c += [dict(case='alias',history=64,parents=p,iterations=2048,calls=4) for p in [1,16]]
 c += [dict(case='host_alias',history=64,iterations=16384,calls=8),dict(case='round_robin',history=64,parents=16,iterations=2048,calls=4),
  dict(case='array_scalar',history=64,iterations=32768,calls=8),
  dict(case='array_large',history=0,large_elements=262144,iterations=32768,calls=8),
  dict(case='array_large',history=0,large_elements=262144,iterations=1,calls=256,temperature='first'),
  dict(case='own_write',history=0,iterations=8192,calls=8),dict(case='volatile',history=0,iterations=32768,calls=8),
  dict(case='empty',history=0,iterations=1000000,calls=16),
  dict(case='cold_transactions',history=64,iterations=1,calls=4096,temperature='first'),
  dict(case='scalar_precast',history=64,iterations=65536,calls=16,phase='recover',temperature='first'),
  dict(case='scalar_precast',history=0,iterations=1,calls=1,temperature='first')]
 return c

def main():
 a=argparse.ArgumentParser();a.add_argument('mode',choices=['pilot','timing','counts','hardware','kernels','perturbation','memory']);a.add_argument('--output',type=Path,required=True);args=a.parse_args()
 build=load(BUILD);assert build['complete'];campaign=Campaign(args.output,build)
 labels=[f'{address}-{visibility}-bare' for visibility in ['single','mvcc'] for address in ['offset','table']]
 if args.mode=='pilot':
  for kind in ['stat','profile']:
   campaign.run(kind,'offset-single-bare',dict(case='scalar_precast',history=0,iterations=65536,duration_ms=800),group='core' if kind=='stat' else None)
 elif args.mode=='timing':
  plan=[(r,c) for r in range(1,6) for c in cohorts()];random.Random(20261113).shuffle(plan)
  for rep,c in plan:
   order=labels if rep%2 else list(reversed(labels))
   for label in order:campaign.run('timing',label,c,rep)
 elif args.mode=='counts':
  for c in cohorts():
   c=dict(c);c['iterations']=1 if c['iterations']==1 else 1024;c['calls']=4 if c['iterations']>1 else (1 if c.get('calls')==1 else 64)
   for label in labels:campaign.run('counts',label.replace('-bare','-observe'),c)
 elif args.mode in ['hardware','memory']:
  probes=[dict(case='scalar_precast',history=64,iterations=65536,duration_ms=2000),
   dict(case='scalar_cast',history=64,iterations=16384,duration_ms=2000),dict(case='alias',history=64,parents=16,iterations=1024,duration_ms=2000),
   dict(case='round_robin',history=64,parents=16,iterations=1024,duration_ms=2000),
   dict(case='array_large',history=0,large_elements=262144,iterations=4096,duration_ms=2000),
   dict(case='cold_transactions',history=64,iterations=1,temperature='first',duration_ms=2000,batch_calls=64),
   dict(case='scalar_precast',history=64,iterations=65536,phase='recover',temperature='first',duration_ms=2000)]
  for c in probes:
   for label in labels:
    for group in (['memory','cache'] if args.mode=='memory' else ['core','memory','cache']):campaign.run('stat',label,c,group=group)
    if args.mode=='memory':continue
    campaign.run('profile',label,c)
    if c['case'] in ['scalar_precast','alias'] and c.get('phase')!='recover':campaign.run('profile',label,c,sampling='stack')
 elif args.mode=='perturbation':
  for case in ['scalar_precast','alias','round_robin']:
   for rep in range(1,4):
    for label in (labels if rep%2 else list(reversed(labels))):
     c=dict(case=case,history=1,parents=16,iterations=16384,calls=4)
     modes=['bare','observe'] if rep%2 else ['observe','bare']
     for mode in modes:campaign.run('timing' if mode=='bare' else 'counts',label.replace('-bare','-'+mode),c,rep)
 elif args.mode=='kernels':
  plan=[(rep,address,k) for rep in range(1,8) for address in ['offset','table'] for k in ['raw_i64','abi_decode','decoded_projection','table_decode']+(['direct_decode'] if address=='offset' else [])]
  random.Random(20261113).shuffle(plan)
  for rep,address,k in plan:campaign.run('kernel',address+'-single-kernels',dict(kernel=k,iterations=10000000,calls=4),rep)
 campaign.finish()
if __name__=='__main__':main()
