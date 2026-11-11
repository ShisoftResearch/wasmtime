# Offset incremental-GC call latency investigation

User request: fix the approximately 1.3-second individual calls observed in incremental collectors, using Astra and TLA+ before semantic implementation. This directory is the design/model lane. Parent owns native integration, local tests, Optane measurements and commits.

Baseline parent-reported measurements on Optane, offset addressing, 4096 distinct nodes, 64 scalar increments, natural scheduling (4096-byte/128-work slices, max_slices=1):

| Measure | Retained | Parallel |
|---|---:|---:|
| Maximum individual GC call | 1.312 s | 1.306 s |
| Longest closed host window | 2.396 s | 2.401 s |
| Sum of GC API calls | 3.639 s | similar, exact report pending |
| Retained closing counter | 1.267 s | 1.837 s, one retry |
| Control finalization counter | 1.393 s | 1.388 s |

The retained control-capture synchronous counter was 2.384 s and overlaps other phase counters; do not sum it again. 50,321 calls included 29,756 closed returns. Mark count 4105 versus graph 4097 reflects the known eight setup objects conservatively retained by the offset F delta. Parent is collecting exact peak-call attribution against immutable baseline binaries before optimized runs. These figures are input evidence from the parent, not measurements run by this lane.

The reference full call was approximately 0.559 s. Its 64 catch-up commits occur after GC and therefore do not create the same log history during F capture. It is not a direct before/after implementation control. The proper control is the same workload/configuration/build conditions for each collector before and after the change.

## Findings

1. RetainedClosing::capture synchronously runs full recovery, current-inventory construction, E/current version difference and current-cut capture/encoding. Retrying preparation repeats this work.
2. FinalControlCapture::step performs linear reconciliation, metadata observation and publication assembly in one call.
3. ReconciledLinearCapture repeatedly computes metadata_stamp: physical inventory plus every block descriptor/log entry/data header. Four subsequent proof-validation calls repeat it within the same read-only native capture interval.
4. The native capture identity already has a monotonic preparing bit set before scoped file/DAX writes. Exact barrier validation also checks execution owner, native capture identity, backing/incarnation/geometry and append-policy revision. These support an opaque reusable read-only observation without weakening the initial semantic scan.
5. A low slice count does not bound these existing synchronous helpers. Splitting only the outer finalization phases helps attribution and worst call scheduling, but still leaves large atomic units and a long aggregate closed interval.

## Selected work

- [Stage 1](STAGE1.md): exact read-only capture token, remove repeated metadata hashing, preserve real linear reconciliation and all initial semantic validation. Independent implementation GO.
- [Stage 2](STAGE2.md): cooperative F snapshot cursor, bounded closed fallback, incremental canonical joins/current inventory/cut generation; shared final-control observations and bounded preparation. Protocol GO; source-level primitive boundedness remains an implementation obligation.

The public collector interface and durable formats remain unchanged. Reference drains the same helpers in the calling thread. Retained and Parallel use configured budgets. Object-table and offset addressing use the same authority rules; ordinary Wasmtime GC is outside this work.

## Model evidence

`evidence-v1/report.json`: **28/28 expected outcomes matched**, before native implementation:

- CaptureObservation: 2 safe cases, 8 deliberate fault counterexamples, 4 positive witnesses.
- SlicedCut: 3 safe budgets, 7 deliberate fault counterexamples, 4 positive witnesses.
- 68,930 distinct states in the five safe runs (counts summed across independent configurations).
- 126,157 distinct states across all runs, including fault/witness searches; this is not a count of unique global behaviors.

The frozen inputs, exact Java/TLC commands, tool hash, native baseline HEAD, per-run counts/traces and compressed complete logs are retained. `stage1-go.json` and `stage2-go.json` bind the handoff documents to their model inputs. Run reproduction:

```sh
python3 experiments/transaction-components/concurrent-gc/offset-pause-fix/check.py \
  --output-dir /tmp/offset-pause-fix-recheck \
  --jar experiments/transaction-components/concurrent-gc/exclusive-retirement-authority-model/evidence-final/tools/tla2tools.jar \
  --jobs 2 --timeout 180
```

Models prove phase/capability safety under their stated assumptions, not nanosecond bounds, native scanner semantics, arbitrary corruption, hardware crash persistence, or endless-commit progress. Every bounded action must map to actually bounded Rust work. Positive witnesses establish reachability, not universal liveness.

## Research ledger

1. Hypothesis: the tracer is responsible for the 1.3-second spikes. Rejected as a sufficient explanation: both collectors have similar offset spikes; native phase counters implicate shared F and control capture.
2. Hypothesis: lower `slice_work` solves it. Rejected: full recovery/hash/encoding runs outside that budget.
3. Candidate: simply split reconciliation, snapshot and encoding calls. Accepted as a small attribution/scheduling step; rejected as the final latency fix because each still contains full scans and transactions remain closed across the calls.
4. Candidate: reuse a snapshot based only on publication counter or selected C serial. Rejected: wrong execution owner/backing/session, native writes and authority changes can invalidate it. Model faults provide counterexamples.
5. Selected Stage 1: exact read-only capture observation with irreversible invalidation before any scoped native write. Existing barrier ownership and preparing bit are cheaper than inventing a new global storage cache. Initial semantic checks and actual linear reconciliation remain.
6. Selected Stage 2: private cooperative F scan, stamp check before every physical cursor use and exclusive handoff. Two invalidations trigger admission closure but never a larger scan unit. Model budgets 1/2/3 all pass.
7. Rejected shortcut: check freshness only at the end. Even if stale results would be rejected, saved physical cursors must not be reused against changed authority before checking. The model has a counterexample.
8. Rejected shortcut: select newest candidates early and discard older-version conflict checks. Not licensed by the model or API; existing all-version canonical joins remain mandatory.
9. No test/build/server mutation by this lane. Native source status and measured improvement are pending the parent's implementation and validation. Timing claims must distinguish single-call latency from the total closed-host interval.
