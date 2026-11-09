from pathlib import Path
import json,sys
out=Path(sys.argv[1]);cases={}
for label in ['copy-baseline-small-2','copy-baseline-large','grouped-small','grouped-large']:
 a=json.loads((out/(label+'-audit.json')).read_text());assert a['copy_observations_valid']
 for c in a['cases']:cases[('old' if label.startswith('copy-') else 'new',c['objects'])]=c
result=[]
for n in [128,1024,8192]:
 old,new=cases['old',n],cases['new',n]
 for raw in ['allocate','copy','finish']:
  for field in ['calls','fences','write_bytes','flush_calls','flush_requested_bytes']:
   assert old['copy_primitives'][raw][field]==new['copy_primitives'][raw][field],(n,raw,field)
 op,np=old['copy_primitives']['publish'],new['copy_primitives']['publish']
 removed=op['calls']-np['calls'];assert removed>0
 assert op['fences']-np['fences']==3*removed
 assert op['write_bytes']-np['write_bytes']==120*removed
 assert old['io']['fence_data_successful_calls']-new['io']['fence_data_successful_calls']==3*removed
 assert old['io']['write_successful_bytes']-new['io']['write_successful_bytes']==120*removed
 result.append({'objects':n,'before':old,'after':new,'removed_publications':removed,'publication_time_reduction_fraction':1-np['nanos']/op['nanos'],'exclusive_time_reduction_fraction':1-new['exclusive_after_open_ns_sum']/old['exclusive_after_open_ns_sum'],'scope':'Matched finite ext4 debug workloads; enabled test observer and no allocation or CPU sampling; successful request counters, not device traffic; native raw-copy operations preserved; three fences and 120 requested write bytes saved for each eliminated wrapper/LP in these actual extents.'})
print(json.dumps({'passed':True,'cases':result},indent=2))
