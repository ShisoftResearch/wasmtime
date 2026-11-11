# GC pause significance audit

Status: completed. The final nine-build matrix passed 924 test executions;
all six final benchmark profiles passed 90 trials; production checks also pass.
[Final measured results and milestones](RESULTS.md),
[native qualification](../qualification/README.md), and
[the implementation record](../README.md) separate correctness from timing.
Exact source hashes, commands, raw logs and hardware/filesystem metadata are
preserved. The original two table A/B runs below each have 18 successful trials;
they are earlier milestones, not the final implementation.

## Reproduce

The prepared [final runners and exact commands](RUNNERS.md) cover all six
schema-2 benchmark profiles and the expanded nine-profile qualification matrix.
They are archived here, syntax/dry-run checked, and await parent execution.

Run from the shared worktree root. Use the parent's selected target directory;
do not start competing Cargo jobs against that target. Set `TMPDIR` explicitly
to the filesystem being measured and keep it identical across A/B runs.

```sh
cargo test -p wasmtime --features transaction-gc-parallel --lib -- \
  gc_pause_audit --ignored --nocapture --test-threads=1
```

Use the same command with these feature lists:

| Profile | `--features` | Collector observations |
| --- | --- | --- |
| table | `transaction-gc-parallel` | retained and parallel |
| offset | `transaction-gc-parallel,transaction-address-offset` | retained and parallel |
| table MVCC | `transaction-gc-parallel,transaction-mvcc` | retained and parallel |
| offset MVCC | `transaction-gc-parallel,transaction-address-offset,transaction-mvcc` | retained and parallel |
| moving | `transaction-gc-offset-moving` | retained, exclusive |
| moving MVCC | `transaction-gc-offset-moving,transaction-mvcc` | retained, exclusive |

These commands retain default features, including `transaction-gc-retained` and
lock-based concurrency control. They do not qualify every concurrency policy.
Each available collector runs three fresh stores for each of three cases.
Compilation and setup are outside the timed intervals. Each successful trial
prints exactly one line starting `gc_pause_audit ` followed by JSON. Preserve
complete logs, exit status, exact command, revision plus dirty diff/source
hashes, Rust version, target/profile, machine, and filesystem with the data.
Only compare trials with matching workload, collector, ABI, MVCC, and build
optimization. Debug measurements are diagnostic, not release latency claims.

Expected correctness outputs (predictions asserted by the harness, **not
timing measurements**; see the raw table observations below):

| Workload | Host roots | Wasm table slots | Volatile length | Volatile sum | Durable objects |
| --- | ---: | ---: | ---: | ---: | ---: |
| control | 0 | 0 | 1 | 30 | 4 |
| root_slots | 4096 | 4096 | 1 | 30 | 4 |
| reachable_records | 0 | 0 | 4096 | 8386590 | 4 |

All cases use the same 4096-element persistent alias array. Before and after
both collections, expected `value=10`, `alias=1`, and `table_matches` equals the
table-slot count. Volatile collection must not defer or reclaim a reachable
object. Reopen must return `value=10`, `alias=1` and the same durable object
count. Host roots, ordinary table contents, and volatile chains are process
local; the reopen checks intentionally cover durable outputs.

## Root enumeration A/B

The parent proposed a temporary benchmark control at the existing Store
enumeration point: force `needs_roots=true`, run profile A, then restore the
actual `durable_gc_needs_root_handles()` predicate and run profile B. Keep the
report instrumentation and all other code, features, budgets and fixtures
identical. This measures unconditional nonwaiting enumeration versus the new
schedule. The existing parallel-worker waiting fast path remains in both, so
it is not an exact replay of every historical implementation.

The temporary override is parent-owned, local measurement code only. Record
its exact diff in the run manifest, then verify it has been removed. No such
override or production benchmark configuration belongs in the final patch.

The parent completed and restored this control. The raw observations are
[unconditional-roots-table.json](unconditional-roots-table.json) and
[cached-roots-table.json](cached-roots-table.json), 18 trials each. For
`root_slots`, summing `root_inventories` across `by_entry_phase` gives identical
counts in all three trials per collector:

| Collector | Unconditional inventories per trial | Cached inventories per trial |
| --- | ---: | ---: |
| RetainedGraph | 589 | 52 |
| ParallelSnapshot | 541 | 5 |

These are measured inventory counts on the table fixture, not measured pause
speedups or evidence that the remaining gaps are insignificant. These files
predate schema 2 and do not contain the new window or per-stage admission-return
counters. Do not reconstruct closed windows from their aggregate call buckets.

Compare `root_slots` against `control` within A and B, then compare A against B:

- Actual `root_inventories`, repeated `root_handles`, and
  `root_enumeration_nanos` in each `by_entry_phase` sample.
- First call, `max_public_call_nanos`, initial admission-closed interval, and
  `closed_admission_windows`. F can begin on a call entered in tracing, so a fresh tracing-phase
  inventory is expected. Cached capture/closing increments should shed repeated
  inventory work; do not assume tracing is inventory-free.
- Inventory count and total time across the whole cycle. Changes in the number
  of parallel polls can affect totals; compare phase maxima as well.

## Admission and stage accounting (schema 2)

`closed_admission_windows` reports `count`, `total_nanos`, and `max_nanos`.
The initiating capture call starts the first window. Subsequently a call
returning `transactions_allowed=false` starts a window at that call's start if
one is not already active. The first return with `transactions_allowed=true`
ends the window at that call's finish. This includes driver/polling time while
admission remains closed and the call that reopens admission. Every open return
splits windows, including open F-preparation polls. The E-completion boundary
and a later full-rebase/F-capture invocation can create a short closed window
followed by open preparation and then a separate exclusive closing tail.

An open-to-open call is not itself an admission-closed window, even though the
Store is busy executing it. `max_public_call_nanos` measures every individual
persistent-GC call, including open-return and completion calls, and therefore
captures such synchronous pauses. These are report-based windows observed by
this polling driver, not instrumentation of the instant admission changes
inside a call. No new guest workload is inserted between polls.

Each `by_entry_phase` sample reports `open_admission_returns`,
`closed_admission_returns`, and `complete_returns`. The first two sum to
`calls`; completion returns also count as open. Entry phase describes state
before the call, while admission flags describe its return. Thus `seal` may
have both open F-preparation and closed handoff/tail returns. The phase's
`nanos` and `max_nanos` cover all its calls; they are not exclusively closed
time. No finer private F substage is inferred from the phase string.

`closing_span_including_open_admissions_nanos` preserves the old
`closing_wall_nanos` span under an explicit name: from the first closed or
complete return's call after initial admission to cycle completion. This span
can include open preparation, multiple closed windows, the E/full-rebase
handoff, and driver time. It must not be called a final pause. Old raw files
still use `closing_wall_nanos` and must be interpreted the same way.

`before_first_admission`, `admitted`, and `closing` retain the original call
buckets: calls through first open noncomplete return; subsequent open
noncomplete returns; and subsequent closed/complete returns, respectively.
They partition calls, not monotone lifecycle stages. In particular, open F
preparation goes into `admitted`; `closing` is not a continuous interval.
`by_entry_phase` is another partition of the same calls; do not sum both
partitions together. `first_admission_wall_nanos` includes driver time between
polls; sums of `nanos` include only public calls. Moving runs have no admitted
window: `before_first_admission` covers the full cycle, the admission/span
fields are null, and the single closed window covers the cycle through its
completion return. Root handle totals count repeated slot visits, not unique
identities or peak retained bytes. `root_enumeration_nanos` is nested within
public-call timing, not additional time to add to it.

## Baseline significance checklist (before implementation)

Known facts below come from source. Timing significance remains an open
measurement question until native runs supply evidence. Proposals are not
implemented by this measurement-only patch.

| Gap | Known fact and observation | Significance evidence needed | Proposal if significant |
| --- | --- | --- | --- |
| Repeated root enumeration | Store enumeration reports actual inventory calls, handles and time; the parent's predicate skips existing capture/closing state. Same persistent graph with 8192 extra alias slots isolates slot load. | A/B raw trials by phase; root time as a fraction of the same call/closed interval, maxima and inventory counts. | Keep cache lifetime tied to frozen capture/closing ownership; retain a fresh F inventory when tracing may close. |
| Reachable volatile records | `ObjectTable::collect_volatile_objects` synchronously traces reachable records, then compacts survivors. `volatile_gc.nanos` measures the public call, with record/live counts and bytes/capacity. Persistent-GC slice budgets do not bound this API. | `reachable_records` versus `control` at matching profile; full reachable count/sum must survive. Separate reclaimed-record count from reclaimed-object count. | Consider staged quiescent collection/compaction with its own budgets and correctness model. |
| Reopen scan and reconstruction | `configure_transaction_components(Open)` includes scan, recovery selection, object-table reconstruction and associated GC work; `Instance::new` is timed separately. File lengths and occupied payload bytes are context, not bytes actually read. | Warm-cache reopen time and durable counts across profiles. This fixture holds the durable graph constant, so it does not establish scan complexity versus durable history size. | Profile internal recovery phases and a separately controlled durable-history size before choosing a checkpoint/index change. |
| MVCC full rebase | Full admission prepares, validates and completes a synchronous rebase. Bounded owned-E `RetainedTrace` keeps the barrier, preserves history and supplies no MVCC view; it must yield before full F admission. Chain counts are sampled around volatile GC. The before-domains hook is not a timer. | Isolated rebase timing is explicitly null. Full-admission call totals include rebase; configuration subtraction cannot isolate it. Trace-admission correctness is qualified separately from latency. | Add a real phase timer if aggregate full-admission MVCC time warrants it; separately model any further admission expansion. |
| Moving-offset full-graph compaction | Store moving completion runs a synchronous graph copy outside `max_slices`. Copied counts/bytes and `control_finalize_nanos` expose the completion tail; that timing also includes control finalization. | Existing larger-graph moving/debug timing evidence plus completing-call maxima and copy sizes. This fixture has only four durable objects; a small result cannot close the large-graph gap. | Model a staged moving protocol with retained source/root protection before replacing exclusive compaction. |
| Capture inventory, F reconciliation, maintenance | Existing synchronous capture and control-finalize reports are retained. `optimization.rs` has finer reconciliation/copy/maintenance observations on alias and distinct records. | Correlate those existing observations with public-call maxima and entire closed intervals; avoid overlapping timer sums. | Continue phase-specific work based on the dominant measured path. |

Suggested decision criteria (proposals): choose an application pause budget
before inspecting the numbers; treat a budget breach, domination of a closed
interval, or material growth with controlled input as a significant gap.
Three raw trials identify candidates; they do not establish p95/p99, cold-device
latency, peak RAM, device traffic, or any hard bound. Keep unmeasured items open.

Complementary evidence and source:

- [Concurrent GC optimization ledger](../../OPTIMIZATION.md) and the existing
  `baseline/optimization.rs` benchmark: large alias arrays and distinct records,
  reconciliation timings, copy primitives, and maintenance phases.
- [Moving-offset design limits](../../../../../docs/shisoft/2026-11-10-moving-offset-gc.md#limits):
  synchronous full-graph movement outside slice limits. This is a design fact,
  not measured latency.
- [Measurement model](MODEL.md). No `debugtimes` raw artifact was found in this
  worker's repository inspection; reference the parent's actual artifact and
  exact profile before using its numbers in a significance conclusion.

This methods document retains the baseline checklist and inventory A/B.
Current outcomes, actual timing observations, memory tradeoffs and remaining
significant pauses are in [RESULTS.md](RESULTS.md). The final collector is not
fully nonblocking and these experiments supply no hard latency bound.
