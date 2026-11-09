from pathlib import Path
import json,sys
r=json.loads(Path(sys.argv[1]).read_text())
by={}
for m in r['measurements']:
 for c in m['summaries']:by[(m['label'].split('-')[0],c['objects'])]=c
results=[]
for n in (128,1024,8192):
 old,new=by['baseline',n],by['packed',n]
 for f in ('inventories','copied_objects','durable_batches','application_commits'):assert old[f]==new[f],f
 assert old['application_commits']==4
 removed=old['encoded_control_records']-new['encoded_control_records'];assert removed>0
 fence_saving=old['io']['fence_data_successful_calls']-new['io']['fence_data_successful_calls']
 encoded_saving=old['encoded_control_bytes']-new['encoded_control_bytes']
 write_saving=old['io']['write_successful_bytes']-new['io']['write_successful_bytes']
 assert fence_saving==3*removed
 assert encoded_saving==40*removed
 # In these extents, eliminated per-record requests are 40 wrapper bytes,
 # one 32-byte LP, one 28-byte data-tail header and one 20-byte log-count header.
 assert write_saving==120*removed
 results.append({'objects':n,'removed_control_records':removed,'saved_fence_data_calls':fence_saving,'saved_encoded_control_bytes':encoded_saving,'saved_application_write_bytes':write_saving,'gc_api_time_reduction_fraction':1-new['gc_call_ns_sum']/old['gc_call_ns_sum'],'exclusive_time_reduction_fraction':1-new['exclusive_after_open_ns_sum']/old['exclusive_after_open_ns_sum'],'final_control_time_reduction_fraction':1-new['phases']['control_finalize_nanos']/old['phases']['control_finalize_nanos']})
print(json.dumps({'passed':True,'cases':results,'scope':'Exact counter relations for these finite matched logical workloads and actual extent geometries; not device bytes, arbitrary workloads or a latency bound.'},indent=2))
