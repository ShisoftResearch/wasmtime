#!/usr/bin/env python3
"""Summarize gc-compare JSONL rows: median [min-max] per cell, in ms.

api = sum of public GC call times; move = moving epoch (control_finalize_ns
minus its in-operation part: the Store's moving wrapper); mark = state
operation time outside the named disjoint phases (tracing/import and other
unnamed work); prep = capture begin+step; close = retained closing;
ctl = control prepare + in-operation finalize + retire + forget;
clean = resident cleanup + whole dead + mixed clean."""
import json, sys, glob, os, statistics
def ms(v): return v / 1e6
def fmt(vals):
    vals = [v for v in vals if v is not None]
    if not vals: return "n/a"
    return f"{ms(statistics.median(vals)):.0f} [{ms(min(vals)):.0f}-{ms(max(vals)):.0f}]"
print("| cell | n | api | mark | move | prep | close | ctl | clean | marked | copied |")
print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
for path in sorted(glob.glob(os.path.join(sys.argv[1], '*.jsonl'))):
    rows = [json.loads(l) for l in open(path) if l.strip()]
    if not rows: continue
    raw = lambda r: r['gc']['timing']['raw']
    f = {
      'api': lambda r: r['gc']['api_time_sum_ns'],
      'mark': lambda r: r['gc']['timing']['residuals']['operation_outside_named_disjoint_work_ns'],
      'move': lambda r: raw(r)['control_finalize_ns'] - raw(r)['control_finalize_in_operation_ns'],
      'prep': lambda r: raw(r)['capture_begin_ns'] + raw(r)['capture_step_ns'],
      'close': lambda r: raw(r)['retained_close_ns'],
      'ctl': lambda r: raw(r)['control_prepare_ns'] + raw(r)['control_finalize_in_operation_ns'] + raw(r)['control_retire_ns'] + raw(r)['forget_control_ns'],
      'clean': lambda r: raw(r)['resident_cleanup_ns'] + raw(r)['whole_dead_ns'] + raw(r)['mixed_clean_ns'],
    }
    cells = [fmt([g(r) for r in rows]) for g in f.values()]
    print(f"| {os.path.basename(path)[:-6]} | {len(rows)} | " + " | ".join(cells) +
          f" | {rows[0]['gc']['marked_objects']} | {rows[0]['gc']['counters'].get('copied_objects')} |")
