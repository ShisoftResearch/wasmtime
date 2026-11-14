#!/usr/bin/env python3
"""Exclusive leaf samples. Categories partition samples, never causal ns costs."""
from pathlib import Path
from collections import Counter,defaultdict
import re,json,hashlib,csv,sys,subprocess
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113')
H=C/'hardware-v1';O=C/'profile-summary';O.mkdir(exist_ok=True)

def category(symbol,dso,source):
 s=symbol.lower()
 if 'wasm[' in s or '/tmp/perf-' in dso:return 'Guest loop / typed ABI / poll checks'
 if 'transaction_mutator_poll' in s:return 'Poll and segment handoff'
 if any(x in s for x in ['tref_cast','acquire_tref','acquire_granule_read']):return 'Permission casts / acquisition'
 if 'cached_direct_identity' in s or 'object_id_for_transaction_ref_handle' in s:return 'Reference identity resolution'
 if 'directref' in s and 'decode' in s:return 'Reference word decode'
 if 'decode_direct_reference' in s:return 'Reference value decode / identity'
 if any(x in s for x in ['decode_direct_value','decode_object_value','objectvalueabi']):return 'Value codec / ABI validation'
 if 'objectread' in s and 'project' in s:return 'Decoded RAM value projection'
 if 'raw::transaction_' in s or 'enter_host_from_wasm' in s or 'catch_unwind_and_record_trap' in s:return 'Shared builtin entry / trap bridge'
 if 'transaction_tstruct_get' in s or 'transaction_tarray_get' in s or 'transaction_tarray_len' in s:return 'Builtin dispatch / return marshalling'
 if 'try_managed_direct_read' in s or 'try_borrowed_direct_read' in s:return 'Direct cached-read orchestration (combined)'
 if 'read_direct_reference_value' in s or 'read_direct_array_len' in s:return 'Direct dispatch / result transport'
 if 'directborrowedview' in s and 'read_admitted' in s:return 'Borrowed projection / bounds / result construction'
 if 'tableborrowedrecord' in s:return 'Table mapped projection / bounds'
 if 'read_table_object_request' in s or 'read_object_request' in s or 'read_struct_field' in s or 'read_array_element' in s:return 'Table / local read orchestration (combined)'
 if 'table_mutator' in s:return 'Table cache / segment management'
 if any(x in s for x in ['direct_mutator_grant','direct_selection_key','direct_mutator_segment','cached_selected','cache_borrowed','cached_frame','cache_frame','directreceivercache']):return 'Direct cache / segment management'
 if 'directuserrecord' in s or 'directuserreadscope' in s or 'user_read::' in s:
  if any(x in s for x in ['select_version','tail_','successor','navigation']):return 'Physical version / forward-chain selection'
  if any(x in s for x in ['into_borrowed_view','frame_facts','attach_','begin_collective','collective_scope']):return 'Cold view / framing / adoption'
  if any(x in s for x in ['resolve','geometry','block_meta','validate_range','read_certificate','version_metadata']):return 'Cold frame / geometry / block certification'
  return 'Selected-record source reads / projection'
 if 'load_rebuildable_forward_cell' in s or 'with_atomic_forward_cell' in s:return 'Forward-cell native access / locking'
 if 'directchain' in s or 'direct_chain::' in s:return 'Publication registry / chain certificates'
 if 'immutablemappedrange' in s or 'readonlymapping' in s or 'pin_immutable_range' in s or 'stablereadrange' in s:return 'Mapping pin / range primitives'
 if 'filebackedmapping' in s or 'mappedregionsource' in s:return 'Mapped-source access / locking'
 if any(x in s for x in ['read_witness','lock_authority','versioned_granule_version','current_object_version','concurrency::','validate_active_read']):return 'CC / semantic version authority'
 if any(x in s for x in ['user_admission','begin_user_transaction','source_lease','source_admission','storageexecutionowner','lock_gc_state']):return 'Source admission / lifetime coordination'
 if 'current_transaction' in s or 'ensure_active' in s:return 'Transaction context / TLS'
 if 'mvcc::' in s or 'visibility' in s:return 'MVCC visibility coordinator'
 if 'transaction::' in s:return 'Other transaction coordination / helpers'
 if any(x in s for x in ['memcpy','memmove','memset','alloc','malloc','free','drop_in_place','btree','slice::','arc<','mutex','rwlock']):return 'Copy / allocation / generic container helpers'
 if '[unknown]' in s:return 'Unresolved samples'
 if '.so' in dso or 'ld-linux' in dso:return 'Other shared-library work'
 return 'Other runtime / Rust helpers'

def parse(p):
 rows=[];current=None
 raw=p.read_text();demangled=subprocess.run(['c++filt','-s','rust'],input=raw,capture_output=True,text=True,check=True,timeout=60).stdout
 p.with_name('samples-demangled.txt').write_text(demangled)
 for line in demangled.splitlines():
  m=re.match(r'^([UKHGu])\s+(\d+)\s+([a-f0-9]+) (.*) \((.*)\)$',line)
  if m:
   current=dict(mode=m[1],period=int(m[2]),ip=int(m[3],16),symbol=m[4],dso=m[5],source='unknown');rows.append(current)
  elif current is not None and line.startswith('  '):current['source']=line.strip()
 for row in rows:row['category']=category(row['symbol'],row['dso'],row['source']) if row['mode']=='U' else 'Kernel / other execution mode'
 return rows
summaries=[];source_rows=[];function_rows=[]
for f in sorted(H.glob('cases/*/receipt.json')):
 r=json.loads(f.read_text())
 if r['kind']!='profile':continue
 assert r['validated']
 path=f.parent/'samples.txt';assert hashlib.sha256(path.read_bytes()).hexdigest()==r['samples_sha256']
 rows=parse(path);assert len(rows)==r['perf_record_counts']['SAMPLE'],(str(path),len(rows),r['perf_record_counts'])
 total=sum(x['period'] for x in rows);groups=Counter();functions=Counter();sources=Counter();ips=Counter()
 for x in rows:
  groups[x['category']]+=x['period'];functions[(x['symbol'].split('+0x')[0],x['category'])]+=x['period'];sources[(x['symbol'].split('+0x')[0],x['source'])]+=x['period'];ips[(x['dso'],x['symbol'],x['source'])]+=x['period']
 cats=[dict(category=k,sampled_weight=v,share=v/total) for k,v in groups.most_common()]
 item=dict(folder=f.parent.name,variant=r['variant'],cohort=r['cohort'],sampling=r['sampling'],samples=len(rows),modes=dict(Counter(x['mode']for x in rows)),periods=dict(Counter(x['period']for x in rows)),record_counts=r['perf_record_counts'],sampled_weight=total,categories=cats,
   top_functions=[dict(symbol=k[0],category=k[1],share=v/total) for k,v in functions.most_common(30)],
   hot_ips=[dict(dso=k[0],symbol=k[1],source=k[2],weight=v,share=v/total) for k,v in ips.most_common(30)])
 summaries.append(item)
 for (symbol,cat),v in functions.most_common():function_rows.append(dict(folder=item['folder'],variant=item['variant'],case=r['cohort']['case'],phase=r['cohort'].get('phase','fresh'),sampling=r['sampling'],symbol=symbol,category=cat,sample_weight=v,share=v/total))
 for (symbol,source),v in sources.most_common():source_rows.append(dict(folder=item['folder'],variant=item['variant'],symbol=symbol,source=source,sample_weight=v,share=v/total))
(O/'profiles.json').write_text(json.dumps(dict(profiles=summaries,interpretation='Exclusive hardware sample shares, source/function bundles; not additive wall-time costs. Inline orchestration remains combined; no precise-IP support, sample skid possible.'),indent=2)+'\n')
for name,rows in [('functions.csv',function_rows),('sources.csv',source_rows)]:
 with (O/name).open('w',newline='') as out:
  w=csv.DictWriter(out,fieldnames=list(rows[0]));w.writeheader();w.writerows(rows)
for r in summaries:
 if r['sampling']=='flat' and r['cohort']['case']=='scalar_precast' and r['cohort'].get('phase','fresh')=='fresh':
  print(r['variant'],'samples',r['samples'],[(x['category'],round(100*x['share'],1)) for x in r['categories'][:8]])
print('ALL_PROFILES',len(summaries),'parsed samples',sum(x['samples']for x in summaries),'no loss/throttle')
