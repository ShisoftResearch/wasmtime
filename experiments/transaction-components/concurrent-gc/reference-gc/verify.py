"""Serialized native feature qualification for the three collector implementations."""
from pathlib import Path
import hashlib,json,os,re,subprocess,sys,tempfile,tomllib
HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[3]
sys.path.insert(0,str(HERE.parent/'pause-reduction/measurements'))
from runner_metadata import source_hashes,host_metadata
TARGET=Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
DEFAULT=tomllib.loads((ROOT/'crates/wasmtime/Cargo.toml').read_text())['features']['default']
REF_ONLY=[f for f in DEFAULT if f!='transaction-gc-retained']+['transaction-gc-reference']
PARALLEL_ONLY=[f for f in DEFAULT if f!='transaction-gc-retained']+['transaction-gc-parallel']
ALL=['transaction-gc-reference','transaction-gc-parallel']
PROFILES={
 'all-table':([],ALL),
 'all-offset':([],ALL+['transaction-address-offset']),
 'all-table-mvcc':([],ALL+['transaction-mvcc']),
 'all-offset-mvcc':([],ALL+['transaction-address-offset','transaction-mvcc']),
 'reference-table':(['--no-default-features'],REF_ONLY),
 'reference-offset':(['--no-default-features'],REF_ONLY+['transaction-address-offset']),
 'reference-table-mvcc':(['--no-default-features'],REF_ONLY+['transaction-mvcc']),
 'reference-offset-mvcc':(['--no-default-features'],REF_ONLY+['transaction-address-offset','transaction-mvcc']),
 'moving-reference':([],ALL+['transaction-gc-offset-moving']),
 'moving-reference-mvcc':([],ALL+['transaction-gc-offset-moving','transaction-mvcc']),
 'retained-without-reference':([],[]),
 'parallel-without-reference':(['--no-default-features'],PARALLEL_ONLY+['transaction-address-offset']),
}
BASE=['durable_gc::reference::tests','state::reference::tests','reference_gc_',
 'transaction::components::tests','automatic_gc_default_matches_compiled_collector_capabilities',
 'recovery_snapshot_tests']
REGRESSION=['interleaved_gc_','parallel_gc_','automatic_gc_','direct_gc_interleaving',
 'moving_offset_gc','completed_mark_read_session','pgc_epoch_observation',
 'durable_gc_public_prepublication_capture_restarts_after_reopen','durable_gc_public_repeated_process_exit',
 'direct_gc::tests','gc_small_copy_batch','small_control_capture','retained_f_capture',
 'raw_copy_large_window','raw_copy_reservation_dax','control_verified_','retained_fresh_factory',
 'retained_store_','retained_cut_','retained_carried_','retained_inventory_',
 'retained_source_description_','volatile_gc_','bounded_heap_','volatile_arena_heap_','transaction_gc_']
profiles=sys.argv[1:] or list(PROFILES)
report={'scope':'Filtered test executions, not the whole repository suite. Reference-only runs its own synchronous contract and shared recovery/selection tests; incremental regressions run in incremental builds.',
 'head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),
 'rustc':subprocess.check_output(['rustc','--version'],cwd=ROOT,text=True).strip(),
 'source_sha256':source_hashes(ROOT),'cases':[]}
logs=HERE/'native-logs';logs.mkdir(exist_ok=True)
failures=[]
with tempfile.TemporaryDirectory(prefix='reference-gc-matrix-',dir=TARGET.parent) as temporary:
 report['host']=host_metadata(ROOT,TARGET,logs,temporary)
 for name in profiles:
  options,features=PROFILES[name]
  filters=BASE+(REGRESSION if not name.startswith('reference-') else [])
  cmd=['cargo','test','--offline','--locked','-j4','--target-dir',str(TARGET),'-p','wasmtime',*options]
  if features:cmd+=['--features',','.join(features)]
  cmd+=['--lib','--','--test-threads=4',*filters]
  log=logs/(name+'.log');print(name,'running',flush=True)
  with log.open('w') as out:result=subprocess.run(cmd,cwd=ROOT,stdout=out,stderr=subprocess.STDOUT,env=dict(os.environ,TMPDIR=temporary))
  text=log.read_text();summary=re.findall(r'^test result: .*|^error.*|^test .*FAILED$',text,re.M)
  counts=re.search(r'test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;',text)
  case=dict(profile=name,command=cmd,exit_code=result.returncode,log=str(log),log_sha256=hashlib.sha256(log.read_bytes()).hexdigest(),source_unchanged=source_hashes(ROOT)==report['source_sha256'],summary=summary)
  if counts:case.update(zip(['passed','failed','ignored'],map(int,counts.groups())))
  if result.returncode or not counts or not case['source_unchanged']:failures.append(name)
  report['cases'].append(case);(HERE/'native-results.json').write_text(json.dumps(report,indent=2)+'\n')
  print(name,':',' | '.join(summary[-7:]),flush=True)
if failures:raise SystemExit('Failed profiles: '+','.join(failures))
