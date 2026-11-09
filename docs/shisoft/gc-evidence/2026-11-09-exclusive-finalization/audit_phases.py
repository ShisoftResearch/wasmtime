import json,sys,hashlib
from pathlib import Path
p=Path(sys.argv[1]);rows=[json.loads(line) for line in p.read_text().splitlines()]
assert rows[-1]=={"record":"complete","passed":True}
assert sum(r["record"]=="allocation_run" and r["valid"] for r in rows)==1
cycles=[r for r in rows if r["record"]=="interleaved_cycle"]
assert cycles
summary=[]
for cycle in cycles:
 key=cycle["objects"],cycle["array_length"]
 calls=[r for r in rows if r["record"]=="retained_gc_call" and r["cycle"]=="interleaved" and (r["objects"],r["array_length"])==key]
 assert len(calls)==cycle["calls"]
 assert [r["call"] for r in calls]==list(range(1,len(calls)+1))
 assert sum(r["complete"] for r in calls)==1 and calls[-1]["complete"]
 assert sum(r["elapsed_ns"] for r in calls)==cycle["gc_call_ns_sum"]
 assert cycle["inventory_e"]==cycle["inventory_next_cycle"]==key[0]
 assert cycle["inventory_f"]==key[0]+1 and cycle["application_commits"]==4
 assert cycle["source_preparation_bytes"]>0 and cycle["copied_bytes"]>0
 assert not cycle["application_io"]["counter_overflowed"]
 for field in calls[0]["phases"]:
  assert sum(r["phases"][field] for r in calls)==cycle[field],field
 for field,total in cycle["application_io"]["counters"].items():
  assert sum(r["application_io"]["delta"][field] for r in calls)==total,field
 for cls,field in [("initial_closed","initial_closed_call_ns_sum"),("open_return","open_return_call_ns_sum"),("exclusive_after_open","exclusive_after_open_ns_sum")]:
  assert sum(r["elapsed_ns"] for r in calls if r["classification"]==cls)==cycle[field]
 summary.append({"objects":key[0],"array_length":key[1],"calls":len(calls),"gc_call_ns_sum":cycle["gc_call_ns_sum"],"exclusive_after_open_ns_sum":cycle["exclusive_after_open_ns_sum"],"phases":{k:cycle[k] for k in calls[0]["phases"]},"io":cycle["application_io"]["counters"]})
print(json.dumps({"passed":True,"ledger_sha256":hashlib.sha256(p.read_bytes()).hexdigest(),"records":len(rows),"cases":summary},indent=2))
