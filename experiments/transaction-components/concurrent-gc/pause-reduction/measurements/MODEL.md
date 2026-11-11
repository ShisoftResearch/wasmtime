# Pause measurement model (before benchmark implementation)

This records the baseline measurement design. Its descriptions of survivor
compaction refer to the original implementation; the current implementation
sweeps without moving survivors. Private F admission was refined afterward.
See [the implementation record](../README.md) for current behavior.

Status: measurement design, not measured results or a proof of bounded pauses.
Production scheduling/state and pressure changes belong to the parent workers.

Keep the existing `INTERLEAVED` persistent alias array constant. Compare three
small cases using the existing engine and file-backed component profile:

| Case | Additional owned host roots | Ordinary Wasm table slots | Reachable volatile records |
| --- | ---: | ---: | ---: |
| control | 0 | 0 | 1 |
| root_slots | 4096 | 4096 | 1 |
| reachable_records | 0 | 0 | 4096 |

All extra root slots alias the same persistent `$left` object. They increase
root enumeration work without increasing the persistent live graph. The volatile
case extends `$volatile` into a chain of distinct nodes, retaining every node;
this exercises tracing and compaction even when no live object can be reclaimed.
Use three independent temporary stores per case and compiled collector. Setup,
module compilation, root creation, guest checks, and storage inventory sampling
stay outside each measured API call.

## Observations and attribution

1. Consume the parent's actual `root_inventories`, `root_handles`, and
   `root_enumeration_nanos` report fields, grouped by entry phase. These count
   the production enumeration path, including registered roots and ordinary
   Wasm globals/tables. No passive element segments are added to this fixture.
   Handle totals count repeated inventories; they are not distinct objects or
   a peak RAM measurement. Compare inventory calls as well as their total time.
2. Time each `transaction_persistent_gc` call with one slice per call. Report
   first-call, before-first-admission, admitted, closing, and completion call
   counts/totals/maxima. These include all work inside the public call, including
   any unsliced enumeration/admission. Compare `root_slots - control` before
   and after the parent's scheduling change at matching call phases and budgets.
   Initial and later admission-closed intervals matter as well as max call time.
   Schema 2 refinement after open F preparation was introduced: measure every
   public call's maximum, count open/closed returns per entry phase, and end a
   closed window on every open return. Record total/max closed-window time;
   never bridge open preparation intervals into a claimed final pause. Preserve
   the old closing span only as `closing_span_including_open_admissions_nanos`.
3. Time one explicit quiescent `transaction_gc` before persistent collection.
   Report its native object/record counts and volatile bytes/capacity. Assert
   that the volatile chain remains intact and no reachable object is reclaimed.
4. After a completed cycle, drop the store and separately time
   `configure_transaction_components(Open)` and `Instance::new`. Report file
   sizes, committed object counts, occupied payload blocks, and exact persistent
   guest outputs before and after reopen. This is a warm filesystem-cache
   reopen observation, not a cold-device scan microbenchmark.
5. MVCC full rebase is synchronous inside GC admission. Existing
   `set_gc_rebase_before_domains_hook_for_test` is a synchronization/fault hook,
   not a duration observation. Without a phase timer, label isolated rebase time
   unavailable; never infer it by subtracting unrelated configurations. Public
   call timings include it on full admissions in MVCC builds. The later checked
   `RetainedTrace` route preserves histories under the same barrier and supplies
   no synthetic MVCC view; the parent forces a fresh full admission before F.

## Correctness and interpretation

Check `value == 10`, `alias == 1`, every table alias (via a guest check), and
volatile chain length/sum after collection. Reopen checks the same durable value
and alias; process-local host/table roots and volatile records are not promised
to survive reopening. Print one JSON observation per successful trial, with
feature choices, exact workload sizes, timings, counts, and observed outputs.

Known fact from source: volatile collection traces reachable records and calls
`compact_records` synchronously; persistent-GC budgets do not bound it. Known
fact from source: moving-offset completion performs full-graph compaction
outside `max_slices`, charging `control_finalize_nanos`. A small persistent graph
here is only a smoke measurement of that tail, not evidence it is insignificant
for large graphs. Existing `optimization.rs` distinct-record and moving-offset
qualification evidence remain complementary; no measurement numbers are claimed
by this model.

Proposed significance rule: agree on an application pause budget before judging
results. Mark a gap significant if its observed maximum breaches that budget,
dominates its admission-closed interval, or grows materially with the controlled
input size. Three trials are exploratory observations, not tail percentiles or
a hard latency guarantee. Record raw JSON and revision/build context for any
baseline/after comparison. An unmeasured gap stays open.
