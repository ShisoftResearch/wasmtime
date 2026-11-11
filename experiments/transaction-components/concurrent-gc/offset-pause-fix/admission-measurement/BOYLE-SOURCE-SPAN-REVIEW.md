# Independent source and timing review — frozen b382 diagnostic

Status: actual diagnostic evidence, not full qualification and not an optimization result. Reviewed source: cd7cb5644b6ad54b47e3f684381e27f0a713b8f8. No new native workload, Cargo run, or source change was performed for this analysis.

## Evidence and independent checks

Carver's evidence index SHA-256 is `0d4e0726ff99e8bfa3c9f4ad2fd0494def100604d9f2fa0ced9d15edea95cc9b`. This review independently checked all 36 result/standard-output hash pairs against that index and the report, all 39 phase exit codes (zero), graph/reopen/final-value equality, and all 64 requested/completed transactions. The report records `source_and_artifact_checks_after=true`. The scope is two server release builds, five server synthetic tests, and 36 native invocations, with fresh stores, fixed trial 1, unchanged 64 transactions, and counterbalanced artifact order. The first measurement had 12 warmups and 24 paired large executions; it does not replace full12/full70/NativePMem13 gates.

The two artifacts compare uninstrumented frozen49 against b382 instrumentation. The negative differences below are measured pair differences, not evidence that added timers intrinsically accelerate GC. Binary layout, scheduling, and compiler optimization may contribute. Two rounds do not establish a statistical correction factor.

## Observed large-case attribution

| Addressing | Collector | Round | First call ms | Snapshot-call child ms | Winning wall ms | API ms | Outside API ms | API share |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| offset | parallel | 1 | 130.461 | 129.740 | 3556.447 | 3464.574 | 91.873 | 97.42% |
| offset | parallel | 2 | 130.369 | 129.651 | 3515.859 | 3427.957 | 87.902 | 97.50% |
| offset | reference | 1 | 552.801 | 128.749 | 552.801 | 552.801 | 0.000 | 100.00% |
| offset | reference | 2 | 556.208 | 132.643 | 556.208 | 556.208 | 0.000 | 100.00% |
| offset | retained | 1 | 131.598 | 130.897 | 3371.320 | 3282.548 | 88.772 | 97.37% |
| offset | retained | 2 | 132.484 | 131.761 | 3411.196 | 3321.531 | 89.665 | 97.37% |
| table | parallel | 1 | 13.833 | 13.168 | 626.753 | 591.432 | 35.321 | 94.36% |
| table | parallel | 2 | 13.685 | 13.030 | 628.892 | 588.095 | 40.798 | 93.51% |
| table | reference | 1 | 240.875 | 13.508 | 240.875 | 240.875 | 0.000 | 100.00% |
| table | reference | 2 | 242.254 | 13.626 | 242.254 | 242.254 | 0.000 | 100.00% |
| table | retained | 1 | 13.313 | 12.643 | 591.579 | 559.819 | 31.760 | 94.63% |
| table | retained | 2 | 14.245 | 13.591 | 595.144 | 563.032 | 32.111 | 94.60% |

For offset retained/parallel, the first snapshot-call child accounts for nearly all of the 130–132 ms first API call. Capture construction is only about 0.35–0.38 ms. The root timer is nanoseconds. This proves the enclosing recovered-snapshot operation is the first-call target; it does not split native recovery, callback cut construction, or recovered-owner destruction. The next four-timer candidate is designed to distinguish those costs.

Winning offset envelopes are 97.37–97.50% API time, with roughly 88–92 ms outside API. Therefore driver polling is not the main cause of these multi-second envelopes. Outside-API time includes bookkeeping, yields and scheduling. These are host unavailability envelopes ending at an open return, not independently observed runtime lock lifetimes or queued-transaction response latency. Winning offsets have zero zero-slice calls.

The largest disjoint named parents differ: retained finalization is about 1.59 seconds, while parallel closing and finalization are each about 1.0–1.14 seconds. Preparation, retirement and roughly 0.71–0.75 seconds of operation residual remain material. The synchronous-capture child overlaps closing/finalization and must never be added to those parent totals. The raw CSV/JSON preserves all exact parent, child and residual values.

## Matched instrumentation differences

| Addressing | Collector | Round | API sum change | Max-window change | GC plus all 64 transactions change |
|---|---|---:|---:|---:|---:|
| offset | parallel | 1 | -4.36% | -4.45% | -1.98% |
| offset | parallel | 2 | -5.53% | -5.57% | -1.12% |
| offset | reference | 1 | -0.80% | -0.80% | +0.77% |
| offset | reference | 2 | +0.22% | +0.22% | -0.30% |
| offset | retained | 1 | -4.67% | -4.90% | -2.41% |
| offset | retained | 2 | -4.34% | -3.91% | -2.24% |
| table | parallel | 1 | +1.55% | +1.62% | +0.30% |
| table | parallel | 2 | -1.79% | -0.74% | -1.19% |
| table | reference | 1 | -0.50% | -0.50% | -0.07% |
| table | reference | 2 | -0.36% | -0.36% | -0.06% |
| table | retained | 1 | +1.62% | +1.64% | +1.21% |
| table | retained | 2 | +4.93% | +4.84% | +4.00% |

The offset incremental API sums are 4.34–5.53% lower with instrumentation in these pairs, while table retained is 1.62–4.93% higher and table parallel changes sign between rounds. Keep raw pairs. Do not normalize future results by a presumed constant overhead. The next cost probe must compare against the same b382 instrumented baseline, not substitute the original frozen49 artifacts.

## Source-backed possibilities, not attributed sub-operation costs

The first-call chain is `durable_persistent_gc_with_collector → with_recovered_region_snapshot → recovered_region_input_inner/recover_region_inner` (or merged region recovery) plus its callback `PreparedCaptureCut::new → RetainedGraphView::capture_current`. Inside the callback, current-cut scanning reselects control, scans seals and physical inventory, and current-inventory selection validates/joins all versions. Those costs share one measured snapshot-call interval; their individual fractions are unknown.

`object_metadata::retained_selected` first builds `groups()` to validate all certificates, every version, and cross-region conflicts, discards that map, then builds another eligible map. `current_inventory` uses an include-all predicate except carried/moving baseline checks. A current-only reuse is a concrete redundant-operation removal hypothesis, not a 130 ms saving claim. Preserve all global validation before baseline-error checks, all old versions, and every per-candidate baseline check. Native group pointer ties differ from eligible value ties. A model/source proof must retain the exact last equal-value representative ordinal; a naive groups-result reuse is insufficient. Historical-cut filtering must remain unchanged. No implementation has been made.

The final/control path remains broad: `FinalControlCapture::step_budgeted` includes fresh observation, shared native validation, reconciliation, cooperative metadata assembly, encoding/publication/verification, and explicit owner disposal. `advance_retained_closing` includes capture preparation, current inventory, union traversal, handoff and current-source/root checks. Current parent timings do not identify which child dominates. Reusing a pre-cleanup proof across cleanup or persistent writes would violate freshness; no such reuse is licensed.

The operation residual is around 5.5–6 microseconds per winning-window call. Source has inline `RuntimePagedGc` take/restore and inline closing/control enums, but the compiler may eliminate moves, and dirty page leaves are Vec-owned. Size alone is not memory traffic and the whole-profile memcpy/memmove samples do not prove this source cause. The next approved pure measurement adds callback and PreparedCut child timers plus take/restore assignment timers and one sizeof scalar. Terminal unused-cycle destruction remains at callback tail. No boxing, cache, directory, budget change, guard reuse, or semantic optimization has been performed.

## Reproducibility

- `boyle-independent-span-review.json`: verified paths and exact numeric rows.
- `boyle-large-spans.csv`: first/closed-window spans for all six large cases in both rounds.
- `boyle-matched-overhead.csv`: all twelve old/new pairs.
- `paired-summary.txt` SHA-256 `498e8bf4a1a6fe33f182356ec4547830982175b06609f5806b5b7131cdac07e6`: independent Carver mechanical extraction.
- Original `evidence-index.json`, diagnostic report, raw outputs and interrupted/failed older receipts remain unchanged.
