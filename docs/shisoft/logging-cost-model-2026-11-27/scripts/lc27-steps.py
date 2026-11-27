import json,sys
for path in sys.argv[1:]:
    for line in open(path, errors="replace"):
        at=line.find("COSTJSON ")
        if at<0: continue
        d=json.loads(line[at+9:]); p=d["probe"]; n=p["commits"]
        print(f"== {path.split('/')[-1]} mean {d['mean_ns']/1000:.1f} us p50 {d['p50_ns']/1000:.1f}")
        for k,v in sorted(p["steps"].items(), key=lambda kv:-kv[1]["ns"]):
            if v["ns"]/n < 300 and v["fences"]==0: continue
            print(f"  {k:32s} {v['ns']/n/1000:8.2f} us  W {v['writes']/n:.1f} A {v['atomics']/n:.1f} Fl {v['flush_lines']/n:.1f} Fe {v['fences']/n:.1f}")
        print("  events", {k: v/n for k,v in p["events"].items()})
