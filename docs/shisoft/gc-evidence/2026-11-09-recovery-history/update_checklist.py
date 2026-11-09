from pathlib import Path
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
report=root/'docs/shisoft/2026-11-09-gc-recovery-history-results.md'
assert report.is_file() and '{{TABLE}}' not in report.read_text()
plan=root/'docs/shisoft/2026-11-02-persistent-gc-next-phase-plan.md'
s=plan.read_text()
assert '2026-11-09-gc-recovery-history-results.md' not in s
s=s.replace('Date: 2026-11-02. Updated: 2026-11-04.', 'Date: 2026-11-02. Updated: 2026-11-09.')
anchor='## Meeting work checklist\n'
addition='''The [recovery/history follow-up](2026-11-09-gc-recovery-history-results.md)
adds exact selected PGC metadata closure and physical record classifications,
within-open addressed GC-record read/repeat counters, and larger real-file
interruption workloads. Three completed default/MVCC matrices cover 72 marking
exits, 72 failed checkpoint attempts, nine failed-open recovery exits and 288
successful cold opens. The interleaved matrix performs 24 committed changes and
24 abort attempts, including new commits after recovery under the same E.
All final inventories and physical reuse checks pass; final PGC record bytes
and log entries are zero (an empty append extent retains its header/block).
Full default/MVCC suites pass 2,019/2,169 tests. This is finite qualification,
not complete native replay/protection accounting or a hard resource bound.

'''
assert s.count(anchor)==1;s=s.replace(anchor,addition+anchor)
old='- [ ] Broaden workload/scale and replay measurements; exact obsolete/staged/replay counters and hard latency/resource guarantees remain unavailable.'
assert old in s
s=s.replace(old,'''- [x] Broaden finite recovery workloads: 128-node/8,192-slot exclusive default and MVCC runs; 256-node/16,384-slot MVCC runs with commit/abort/reference updates and allocations across cold recovery; eight marking and eight failed-batch exits per interrupted graph, ancillary failed-open recovery and physical reuse.
- [x] Measure selected PGC metadata closure, other published history and unreferenced images with exact record/tail reconciliation; count addressed GC-record reads/repeats within successful and failed opens. Sample ordinary censuses while keeping mandatory interruption/recovery/terminal snapshots; preserve raw ledgers and auditor controls.
- [ ] Add late-cycle interruption/recovery measurements, extend scale/workloads as needed and measure complete object-body/control/reader protection accounting, exact obsolete/reclaimable or failed-attempt bytes, total native/application replay and discarded graph-trace work. Current counters are narrower; hard resource/pause bounds are not this phase's completion criterion.''')
old='| Measure long-cycle retained history; 38:14–40:29 | Finite interruption and ext4 E/closing memory/occupancy measurements pass; exact obsolete/staged bytes and replay work remain unmeasured | Extend measurements alongside the implemented mode to report version retention, occupancy, recovery cost and final reuse. Add missing counters where needed for the storage decision. Defer mid-cycle history retirement unless measured pressure justifies it. |'
new='| Measure long-cycle retained history; 38:14–40:29 | Larger interruption/interleaving matrices, exact PGC metadata classes, selected closure and within-open GC read/repeat counters pass; complete protection and native replay/trace accounting remain open | Use the November 9 recovery/history report and ledgers for finite retention, recovery and physical reuse observations. Unreferenced metadata is not inferred reclaimable. Add broader workloads and missing counters before changing storage retirement; no mid-cycle retirement is added by this batch. |'
assert old in s;s=s.replace(old,new)
plan.write_text(s)
p=root/'docs/shisoft/2026-11-09-gc-relocation-packing-results.md'
s=p.read_text();s+='''
The next [recovery/history qualification](2026-11-09-gc-recovery-history-results.md)
now records broader interrupted interleaving, selected metadata/history byte
accounting, within-open GC read observations and eventual physical reuse. Its
instrumentation and workload settings are separate from these copy-path trials.
''';p.write_text(s)
