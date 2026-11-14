# Trace steering — 2026-11-11

Recommendation: finish the benchmark lifecycle correction, retain the runtime recovery guard, and measure the current collector's continuous admission closures before another full comparison campaign. The next optimization target should be less work while admission is closed, not merely shorter individual calls. Parent accepted this direction. This memo is read-only evidence review; no workloads or source changes were performed.

## What the evidence says

The failed frozen49 campaign has 419 terminal results: 418 passed and one failed, plus one interrupted attempt without a result. Of the passes, 392 are warmups, 22 are GC measurements, and four are CC measurements. This is incomplete coverage, not a completed component comparison. The precise failure is worker-12 in the wound-wait/file-backed/write-skew/16-worker warmup-and-measurement phase, native exit 101: `cold writer restoration requires idle nonquarantined cohort`.

The source chain explains a lifecycle error in the benchmark oracle: `runner.rs::read_pair_with_gate` holds a shared maintenance gate, then `workload.rs::read_values` constructs a new transaction state. File-backed opening restores cold writer authority, while unrelated pairs may hold live publication leases. The initial worker startup barrier does not protect these later oracle opens. Reusing the already-open inactive worker state for a fresh ordinary read transaction is the narrow correction. Keep cold recovery's idle requirement, pair checks, restore checks, concurrency and scheduling unchanged. Kepler's proposed real sibling-lease regression directly distinguishes the old invalid cold open from the supported ordinary read; applied patch review and execution remain separate obligations.

Single-trial matched diagnostic results (milliseconds):

| Addressing / collector | Original API / closed window | 00fc API / closed window | ABC API / closed window |
|---|---:|---:|---:|
| Offset retained | 833.6 / 2157.2 | 341.0 / 3472.3 | 131.4 / 3524.6 |
| Offset parallel | 511.8 / 2654.4 | 214.5 / 3695.8 | 128.6 / 3725.7 |
| Table retained | 46.8 / 478.1 | 46.9 / 622.3 | 35.2 / 580.3 |
| Table parallel | 46.4 / 515.8 | 46.6 / 662.8 | 35.1 / 614.7 |

ABC reduced peak calls, but offset aggregate API time is essentially unchanged against 00fc: retained 5.652s versus 5.644s; parallel 3.774s versus 3.760s. Calls increased from 172,484 to 196,920 and 111,632 to 127,517. This supports investigating repeated work and admission-held overhead; it does not establish which operation causes it. A alone had no measured benefit. These single trials establish observations, not statistical rankings.

The current offset peak is the first call. Its root-enumeration timers are only 1,950ns and 2,313ns, while named preparation/capture counters are zero. The remaining 131/129ms is unassigned, not evidence that root enumeration dominates. The table peaks are substantially attributed to control retirement (~35ms). Aggregate retained-close, synchronous-capture and finalization counters overlap and must not be added as independent costs.

Compare equal completed application work too: ABC offset retained finishes GC plus all 64 transactions in 9.840s, versus parallel 10.978s and reference 22.299s. Parallel's GC interval alone is shorter (6.270s), but it completes only 38 transactions during GC and 26 afterward; retained completes all 64 during GC. Transaction-call percentiles omit time waiting for admission in this single-mutator driver. Neither those percentiles nor GC wall time alone represent application response latency.

## Cheapest next measurement

1. **Keep correctness independent.** Review the two-file benchmark patch; execute the deterministic real-publication-lease regression and the fixed-schedule 16-worker oracle test, then rerun the actual failed canonical case on the corrected artifact. Preserve the failed49 receipts. No runtime/protocol redesign or weakened guard follows from this failure.
2. **Obtain one current49 diagnostic profile if profiling is usable**, using the unchanged offset-retained workload, placement and binary identity, fresh data, and no competing work. An unchanged binary can provide current callchains and existing counters, but cannot recover missing source-level spans. Preserve the no-profile matched result; profiling timings are diagnostic only. Do not require another lengthy profiler setup if narrow instrumentation is cheaper.
3. **Instrument the unassigned first call in an isolated candidate.** In `store/gc.rs::collect_persistent_transaction_objects_in_place`, retain the root timer and measure wrapper overhead separately. In `state.rs::durable_persistent_gc_with_collector`, put exclusive spans around admission acquisition/exit, typed-handle authentication, `stabilize_gc_log_history`, `with_recovered_region_snapshot` (including `PreparedCaptureCut::new`), manifest recovery if taken, `start_paged_gc_capture`, and `advance_gc_capture`. These are actual untimed first-entry boundaries, not assumed culprits. Attribute destructor/return residual explicitly. Avoid adding inclusive child times to their parent.
4. **Attach breakdowns to the longest closed window**, not only the longest call. The benchmark `src/main.rs` loop already starts a window before each API call and ends it at an open return. Record the winning interval's first/last call, calls and zero-work polls, sum of API durations, and wall time outside API calls. Record exclusive top-level state dispatch times for retained closing, control initialization/preparation, final capture, retirement and forgetting. Separate one-time constructor cost, guarded cursor-step cost and final handoff/teardown. Use aggregate counters plus transition events, not one JSON record per tiny call. Keep current workload parameters and assertions.
5. **Validate measurement code before interpreting it.** Test window accounting with open-returning calls, multi-call closures, zero-work polls and completion; require closed-window wall >= summed API time and preserve the existing max-window >= max-call check. Instrumentation must not change admission, budget, errors or effects. Build affected diagnostic variants, run their correctness/reopen validators and compare instrumented versus uninstrumented overhead with the same workload. No new TLA model is needed for measurement-only edits; any later change to guard reuse, admission or cursor semantics needs its own model/source gate and native qualification. Repeat the small matched cases before claiming a performance improvement; the 70-build/full campaign remains the later comparison gate.

If most closure time is in API work, optimize the measured dominant work while preserving validation gates. If a material fraction is between calls, first address measured driver/polling overhead without disguising the unchanged collector admission interval. Reopening admission across preparation is a semantic design decision only after this attribution; smaller slices alone already failed to reduce closures.

## Profile hints and limits

The available v6 profile belongs to **00fc, not current49**: 4,120 user-cycle samples, zero lost. `Index::decode` accounts for 16.12% self samples, with `read_index`/`seek`/`next_pending` ancestry. Source `durable_gc/paged/retained.rs::next_pending` searches committed pages from key zero per lookup; `paged.rs::seek` decodes index paths. This is a concrete candidate for measuring repeated traversal, not proof of quadratic complexity or of the current closed-window cause. Do not introduce a cache or change traversal yet.

The same old profile's final-observation group is ~6.97% inclusive, storage-key group ~2.51%, and fstat ~1.27%; these groups overlap and exclude kernel cycles. They cannot establish current C benefit or explain the current peak. Current49 callchains and window-specific attribution are missing.

Current correctness qualification remains 29,212 passed / zero failed / 253 ignored / zero filtered across 12 profiles, and the small diagnostic passed 12/12. Neither means the failed full comparison completed. The small diagnostic covers lockbased single-version, one host mutator, FileBacked storage on Optane filesystem and nonmoving GC. Native PMem's 13 tests are separate; there is no integrated NativePMem GC or power-cut claim. Eight PMem plan placeholders and 644 unsupported entries remain distinct from executable results.

Evidence: `diagnostic-comparison.json`; `diagnostic/results/attempts/*4096*/000001/main.stdout`; `phase-counters.csv`; `operator-report/failed-campaign-v1.json`; `operator-report/status-evidence/failed-campaign-v1-priority/main.stderr`; `operator/failed-campaign-copy-receipt.json`; and `~/.cache/wasmtime-gc-perf-offset-retained-20261111-v6/{profile-validation.json,hot-callchains.json,final-observation-hotchains.json,perf-report-self.txt}`. Frozen source inspected at `gc-context-bootstrap-2026-11-11`, HEAD b943b087a7 / source-freeze 49f66ea3… .

## Addendum: current49 profile, reviewed 2026-11-11

The new capture is now local and verified; the earlier statements above remain a record of what was available then. Source freeze is 49f66ea3…, full70 build manifest 1b364d2a…, binary 7bfa6c53… (not the earlier cb5385 diagnostic binary). The unchanged offset-retained 4,096-node/64-transaction natural-mutating case ran on CPUs 0–7, node 0. It produced 3,151 reported and decoded samples, zero lost, and passed the strict graph/ABI/work/reopen checks. The actual waited docker/perf exit chain is zero; an independently waited native exit is explicitly **null**, not invented. There was one capture, no retry. I independently checked all 16 local copied files against `evidence-index.json` (SHA256 585a0502f7af9b3fcf3694f631c05f9248bc0f2f20d7690fa7a63711f7eb6582); no mismatches. Raw perf.data remains remote with recorded hash a6363d83… .

The largest named self cost remains `Index::decode`: **17.55%** of sampled user-cycle periods in current49 versus **16.12%** in old00fc/v6. Its visible callers still include `read_index` and repeated `seek::descend`, with some stacks reaching `next_pending`; `load_leaf` also appears. `Reader::link` is 2.97% self (old 3.08%). The unresolved libc address at 10.84% self is not assigned a guessed function name.

I also recomputed inclusive groups directly from each raw `perf-script.txt`: for each sample header, take its `cycles:u` period once if any frame matches the named group, then divide by the sum of all sample periods. This reproduces the old stored final-observation percentage. The group percentages **overlap** and are not additive:

| Visible stack group | Old00fc/v6 | Current49 |
|---|---:|---:|
| Index decode | 19.382% | 20.627% |
| read_index | 22.392% | 23.437% |
| seek | 20.475% | 21.190% |
| next_pending | 3.003% | 3.805% |
| load_leaf | 2.401% | 2.595% |
| RetainedSnapshotCursor::advance | 17.727% | 17.569% |
| FinalCaptureObservationCursor::step | 6.974% | 6.124% |
| storage_coordination_key | 2.509% | 0.464% |
| fstat or File::metadata | 1.272% | 0 sampled |

The denominators are 52,908,531,669 sampled periods across 4,120 samples for v6 and 51,586,550,139 across 3,151 for current49. No sampled fstat/metadata frame does not prove those calls never execute. Smaller storage-key share is consistent with the implemented held-file-key reuse, but a cross-build whole-execution sample cannot isolate C's benefit or establish absolute time saved.

**Steering update:** prioritize index traversal/decoding alongside retained snapshot/recovery scanning when interpreting the upcoming phase measurements; repeated file-key/fstat work is now a lower-priority hypothesis. Source inspection shows `next_pending` begins each committed-tree search at key zero, and `seek` decodes index paths; this is a plausible repeated-work mechanism, not proof of quadratic behavior. Completed-live scans already have a slice-local leaf reuse path, so a blanket claim that all lookups lack reuse would be wrong. Do not implement caching, cursor changes or weaken validation based on this profile alone.

The new profile still spans setup, GC, application transactions and reopen. Outer stacks are frequently incomplete: the unknown 0xffffffffffffffff tail appears in ~53.57% of weighted current samples, and the preserved receipt records mapping/unwind warnings. Consequently the small visible `next_pending` share is not a complete accounting of its callers. Sampling is user-cycle scoped, not kernel-time attribution. This evidence neither locates the 131ms first-call cost nor proves that index traversal dominates the 3.5–3.7s winning closed window. Keep the narrow first-entry/window measurement plan and full-matrix hold unchanged; model any subsequent semantic optimization only after that attribution.

Current evidence directory: `/home/shisoft/.cache/wasmtime-gc-perf-offset-retained-49-20261111-v1/`, especially `evidence-index.json`, `profile-validation.json`, `validation.json`, `perf-report-self.txt`, `perf-report-children.txt` and `perf-script.txt`. Derived-group patterns used: `5Index6decode`, `10read_index`, `5paged4seek`, `12next_pending`, `9load_leaf`, `22RetainedSnapshotCursor7advance`, `29FinalCaptureObservationCursor4step`, `storage_coordination_key`, and `fstat|4File8metadata`.

## Addendum: matched admission measurements, reviewed 2026-11-11

The cd7/b382 measurement run actually completed two release builds, all five server synthetic tests, and 36 native invocations with exit zero. The report is `diagnostic-36-passed`, `final_qualified=false`, with post-run source/artifact checks true. I independently verified all 363 copied evidence files (no hash/size mismatches) against `/home/shisoft/.cache/wasmtime-gc-admission-measurement-cd7cb5644b-v2/evidence-index.json`, SHA256 0d4e0726ff99e8bfa3c9f4ad2fd0494def100604d9f2fa0ced9d15edea95cc9b, and parsed all 36 raw result rows.

The offset incremental first call is 130.369–132.484ms. Its entire recovered-snapshot call accounts for 129.651–131.761ms; capture construction is only 0.353–0.382ms. This settles the earlier coarse attribution: the first-call target is recovery/snapshot/cut construction, not root enumeration or physical epoch observation. It does not yet distinguish full recovery from the callback's retained-cut/inventory construction.

| Instrumented winning window | Round 1 | Round 2 |
|---|---:|---:|
| Offset retained wall / API / outside API, ms | 3371.320 / 3282.548 / 88.772 | 3411.196 / 3321.531 / 89.665 |
| Offset parallel wall / API / outside API, ms | 3556.447 / 3464.574 / 91.873 | 3515.859 / 3427.957 / 87.902 |

These windows contain 124,994 retained calls or 127,438 parallel calls and **zero zero-slice polls**. Approximately 97.4–97.5% of their wall time is inside GC APIs. Driver polling is not the principal explanation. Offset retained's disjoint finalization is 1590–1594ms, preparation 483–484ms, retirement 204ms, and closing 184–185ms within the winning interval. Parallel's closing is 1132–1137ms, finalization 1015–1046ms, preparation 314–316ms and retirement 143–145ms. Nested synchronous-capture time must not be added to these parents. Unassigned callback work remains 706–745ms (retained) and 716–722ms (parallel).

Instrumentation is not a demonstrated speedup or zero-cost observer. Compared with the matched uninstrumented full70 artifacts, API totals were 4.34–4.67% lower for offset retained and 4.36–5.53% lower for offset parallel. Table retained instead increased 1.62% and 4.93%; table parallel changed +1.55% and -1.79%. The actual call counts match within every pair. Two counterbalanced rounds do not identify why these deltas occur. Future optimization comparisons should use the **same instrumented baseline**, not claim the negative overhead as an optimization result.

Source review found a definite repeated operation inside the snapshot callback: `current_inventory` reaches `retained_selected`, which runs `groups()` for complete all-version/certificate validation, discards that joined map, and builds another joined map although current-view eligibility is always true after baseline validation. A possible tiny local optimization would retain the first map and still check every candidate's carried/moving baseline in original order. It must preserve the old last-value-equal representative-region behavior, all older-version conflicts and validation-before-baseline error priority. This avoids a repeated operation; its fraction of the 130ms is **unmeasured**. The broader fresh-cut reuse idea must handle genesis/NoC too: a Some(selected)-only shortcut misses this fixture. Neither proposal currently has implementation GO.

The priority remains reducing multi-second closed runtime work. One useful next diagnostic distinction is recovery versus retained-cut/inventory construction within the first snapshot, and subphases of finalization/closing plus the callback residual. The residual is roughly 5.5–6 microseconds per winning-window call across table and offset cases. Inline `RuntimePagedGc` take/restore and dispatch/bookkeeping are candidates to measure, not proven causes; an unresolved libc sample is not evidence that a particular move dominates. No boxing, cache, cursor or admission change follows yet. Keep any follow-up timing narrow and preserve all workload parameters. Choose one cost-effective semantic optimization only after source equivalence and a small model with stale/skip-work fault witnesses; do not spend a large protocol redesign on an unmeasured duplicate join.
