import json, sys, statistics as st, collections
d = sys.argv[1]
med = lambda xs: st.median(xs)
V = ["table-single", "offset-single", "table-mvcc", "offset-mvcc"]

rows = collections.defaultdict(list)
for line in open(f"{d}/retained_collector_baseline.txt"):
    v, inv, js = line.split(" ", 2)
    o = json.loads(js)
    rows[(v, o["workload"])].append(o)
print("## retained_collector_baseline (median over trials; n)")
hdr = "variant workload n tx_p50_us tx_max_us gc_p50_us gc_p95_us excl_max_us gc_calls tx_wr_B gc_wr_B retired_MiB peak_MiB final_MiB final_obj"
print(hdr)
for w in ["quiet", "writes"]:
    for v in V:
        os_ = rows[(v, w)]
        if not os_: continue
        f = lambda k, i=None: med([(o[k][i] if i is not None else o[k]) for o in os_])
        print(v, w, len(os_),
              f"{f('transaction_ns',0)/1e3:.1f}", f"{f('transaction_ns',2)/1e3:.1f}",
              f"{f('gc_step_ns',0)/1e3:.2f}", f"{f('gc_step_ns',1)/1e3:.1f}", f"{f('exclusive_max_ns')/1e3:.0f}",
              f"{f('gc_calls'):.0f}", f"{f('transaction_write_bytes'):.0f}", f"{f('gc_write_bytes'):.0f}",
              f"{f('gc_control_retired_bytes')/2**20:.1f}", f"{f('sampled_peak_occupied_bytes')/2**20:.1f}",
              f"{f('final_occupied_bytes')/2**20:.1f}", f"{f('final_objects'):.0f}")
        # spread
        ex = [o['exclusive_max_ns'] for o in os_]
        print("   excl_max range us", f"{min(ex)/1e3:.0f}-{max(ex)/1e3:.0f}",
              " tx_p50 range us", f"{min(o['transaction_ns'][0] for o in os_)/1e3:.1f}-{max(o['transaction_ns'][0] for o in os_)/1e3:.1f}")

prows = collections.defaultdict(list)
for line in open(f"{d}/gc_pause_audit.txt"):
    v, js = line.split(" ", 1)
    o = json.loads(js)
    prows[(v, o["workload"])].append(o)
print("\n## gc_pause_audit (median over trials; n)")
print("variant workload n cycle_ms max_call_us closed_win_max_ms closed_win_total_ms closed_count finalize_ms reopen_ms volatile_gc_ms marked copied copied_KiB final_obj final_MiB slices")
for w in ["control", "root_slots", "reachable_records"]:
    for v in V:
        os_ = prows[(v, w)]
        if not os_: continue
        g = lambda fn: med([fn(o) for o in os_])
        print(v, w, len(os_),
              f"{g(lambda o:o['cycle_nanos'])/1e6:.2f}", f"{g(lambda o:o['max_public_call_nanos'])/1e3:.0f}",
              f"{g(lambda o:o['closed_admission_windows']['max_nanos'])/1e6:.2f}",
              f"{g(lambda o:o['closed_admission_windows']['total_nanos'])/1e6:.2f}",
              f"{g(lambda o:o['closed_admission_windows']['count']):.0f}",
              f"{g(lambda o:o['control_finalize_nanos'])/1e6:.2f}", f"{g(lambda o:o['reopen_nanos'])/1e6:.2f}",
              f"{g(lambda o:o['volatile_gc']['nanos'])/1e6:.2f}",
              f"{g(lambda o:o['marked_objects']):.0f}", f"{g(lambda o:o['copied_objects']):.0f}",
              f"{g(lambda o:o['copied_bytes'])/1024:.1f}", f"{g(lambda o:o['final_persistent_objects']):.0f}",
              f"{g(lambda o:o['final_occupied_payload_bytes'])/2**20:.1f}", f"{g(lambda o:o['slices']):.0f}")
