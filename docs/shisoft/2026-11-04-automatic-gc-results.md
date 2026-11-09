# Automatic GC maintenance and retained-view measurements

November 4, 2026. Implementation follows `af5d732e38` in
`.worktrees/gc-interleaving`, branch `gc/interleaving-2026-11-04`.
This is a results/task record; the Eliot-facing design document remains deferred.

## Implemented behavior

Applications can enable automatic persistent collection once after creating or
opening checked storage:

```rust
store.set_transaction_persistent_gc_schedule(Some(
    TransactionPersistentGcSchedule::default(),
))?;
```

Normal typed and dynamic function calls then advance maintenance at outer host
boundaries. Results are converted into registered roots before post-call GC.
Nested guest/host callbacks do not run GC. Reopening can require GC before any
Instance exists, so instance creation services pending maintenance before its
allocation/start function as well.

A closed maintenance stage can defer a call with
`TransactionPersistentGcBackpressure`. This error means the guest has not
executed; retrying advances another bounded invocation. A GC error **after** an
executed call leaves that call's original result/trap unchanged and appears in
`transaction_persistent_gc_status().last_error`. This prevents an application
from repeating an already committed operation because maintenance failed.

Scheduling has no background thread. An idle event loop can use
`poll_transaction_persistent_gc()` to advance an active/requested cycle without
inventing a guest call. `request_transaction_persistent_gc()` latches a request.
Re-enable the process-local schedule after reopen; the existing durable GC
manifest, not a new scheduling log, restores the active cycle.

The default schedule starts after 32 completed outer calls and allows eight
slices per boundary. MVCC builds start interleaved cycles; default builds keep
the exclusive mode. Options are configurable and are not universal workload
thresholds. Optional pressure sampling is disabled by default. Unsafe raw calls
keep their existing rooting obligations and do not invoke automatic collection.
The supported execution mode remains one quiescent Store with exclusive access
to checked storage. Slice limits do not bound synchronous setup, recovery,
record reconciliation, total memory, or wall-clock pauses.

## Decisions checked with TLA+

The new [models and results](../../tests/transaction_gc_tla/automatic_scheduling/RESULTS.md)
matched **39/39 expected outcomes**: 12 positive checks, 23 invariant controls or
witnesses, and four temporal controls. The evidence includes frozen inputs,
exact commands, hashes and all compressed TLC logs. These are bounded component
checks, not a machine-checked composition or Rust refinement proof.

| Decision | Evidence and selected implementation |
| --- | --- |
| Where to run maintenance | Early collection loses returned roots; nested collection violates the outer-boundary rule. Run after result rooting and outside live guest frames. |
| How to report a maintenance failure | A retroactive application error violates the committed-result property. Record post-call GC errors separately; refuse only before an unexecuted call. |
| Whether RAM counters need persistence | Recovering the existing durable cycle works after counters are lost. Keep scheduling counters/requests in RAM; preserve existing GC publications. |
| Whether to do work on returning calls | Ongoing-call progress holds with owed post-call marking work; skipping it permits fair starvation. Service the active cycle on returning outer calls. |
| Whether periodic or sampled thresholds reserve space | Burst allocations, sampling gaps, fragmentation, old checkpoints and pins give counterexamples. Keep checked native allocation/reservation refusal; do not invent a hard reserve from a watermark. |
| What to do if collection finishes below the watermark | Repeated collection against unchanged geometry wastes work. Hold entries, age probes by attempts including refused calls/polls, and retry after observed geometry change, explicit request or reconfiguration. |

The toy cost witnesses show that sampling adds work to zero-allocation reads;
they do not establish real throughput or an optimal schedule. The lean policy
uses counters plus existing durable manifests, with optional amortized probes.
Real fixed-capacity workload counters compare periodic intervals separately.

On ext4, the same 96 non-idempotent increments plus one value read, with pending
work drained, produced:

| Mode / interval | Completed cycles | Deferred entries | Successful GC metadata payload bytes |
| --- | ---: | ---: | ---: |
| MVCC / 8 calls | 10 | 438 | 536,976 |
| MVCC / 32 calls | 2 | 86 | 116,720 |
| Exclusive / 8 calls | 12 | 490 | 321,764 |
| Exclusive / 32 calls | 3 | 121 | 87,818 |

All variants preserved the exact increment count, completed cycles, reused
native block generations and reopened with the latest value. MVCC variants
also committed writes during marking. The longer tested interval reduces
maintenance traffic/deferrals while allowing more garbage/history between
cycles. These are finite counter observations with a 256-block fixture, not a
globally optimal interval, equal-retained-history comparison or throughput claim.

## Storage pressure

An optional per-region whole-block watermark triggers maintenance and gates new
function entries. Probes also report the largest free run. Sampling holds the
runtime admission interlock, excluding concurrent users/attachments during the
metadata observation. It reads mapped metadata only at the configured attempt
interval and after pressured completion; it does not scan the heap per commit.

If a completed cycle still misses the watermark, `pressure_hold` prevents
repeated cycles until a later probe observes changed geometry, or the host
requests/reconfigures. Probes count refused and idle-poll attempts so closed
admission cannot prevent detecting newly available space. Observation failures
also deny admission until a successful observation resolves them.

Whole free blocks exclude active-chunk tails and do not prove allocatable
contiguous capacity. One guest interval can allocate arbitrarily much. There is
no universal guarantee that a sampled watermark leaves enough room for all
future marking, F, copying and control records. Actual native reservations and
checked refusal preserve storage safety when progress is impossible. Adequate
space, returning guest calls, further host opportunities and eventual pin
release are explicit progress assumptions.

## Retained-view RAM accounting

New observations distinguish the E inventory/version maps, prepared-record
metadata, layouts, closing current inventory and Keep/delta payloads. They are
read-only observations and introduce no directory, cache, spill or memory cap.

On this 64-bit build, the occupied inline metadata lower bounds are:

| Objects | Fresh E bytes | E after preparing every source |
| --- | ---: | ---: |
| 128 | 82,208 | 90,400 |
| 1,024 | 644,896 | 710,432 |
| 8,192 | 5,146,400 | 5,670,688 |

These count inline structures and occupied key/value payloads. They exclude
BTree nodes/slack, spare Vec capacity, secondary layout-index allocations, Arc
targets, mapped pages/cache, the resident object table and separate GC buffers.
They are **not total E heap/RSS estimates**. Allocator-origin snapshots and
whole-process RSS are recorded separately. At fixed object count, the large-array
comparison checks that increasing body length does not increase these E index
counts/inline bytes.

The standalone allocator's **GC-origin requested-current byte deltas** were:

| Objects | After capture | After preparation | After dropping E |
| --- | ---: | ---: | ---: |
| 128 | 146,304 | 161,712 | 0 |
| 1,024 | 1,183,536 | 1,309,056 | 0 |
| 8,192 | 9,437,088 | 10,438,608 | 0 |

The large-array case matched the 128-object row. These are scoped allocation
origin observations, excluding allocator overhead and mapped pages, rather than
whole-process snapshot subtraction. The zero drop delta demonstrates release
of the observed GC-origin allocations; it is not a general heap-leak proof.

Closing can hold E and a complete current inventory/Keep set simultaneously.
The ledger samples their counts and combined inline lower bounds at every GC
return. Component maxima need not coexist; internal transient allocations can
be missed within a call. The allocator sample associated with the largest
observed closing payload is not a measurement of F-exclusive memory.

The ext4 matrix uses 128, 1,024 and 8,192 objects plus a 128-object large-array
case. It captures, prepares and drops a standalone E while holding a real
runtime GC exclusion permit, then exercises newer commits, finalization and
later reclamation through the public collector. The inventory goes N → N+1 → N:
the replaced E-only object survives this cycle and is collected by the next.
Profiled runs measure requested allocations; profiling-disabled runs supply
timings. Physical block/file occupancy and OS RSS remain separate quantities.

Profiling-disabled **manual public-GC** timings on ext4, debug build, using
64 slices per invocation (not the automatic scheduler's default eight):

| Objects / array slots | GC call time sum | Exclusive-after-open time sum | Longest exclusive call |
| --- | ---: | ---: | ---: |
| 128 / 128 | 1.614 s | 1.224 s | 194.61 ms |
| 1,024 / 1,024 | 12.013 s | 8.731 s | 419.27 ms |
| 8,192 / 8,192 | 94.676 s | 66.644 s | 2,764.65 ms |
| 128 / 131,072 | 43.747 s | 1.890 s | 177.91 ms |

Exclusive-after-open includes F setup, checkpoints, copying, publication and
cleanup. It excludes host gaps and is not isolated F time. Mutators remain
closed across those final calls. **This is still a substantial availability
bottleneck at larger object counts.** Scheduling does not remove it; reducing
that cost needs separate measured work on final-copy/control publication.

The 8,192-object case sampled 3 occupied payload blocks before collection, a
peak of 70, 15 at completion and 24 after the next cycle. The logical inventory
nevertheless changed 8,192 → 8,193 → 8,192 as expected. Logical object collection
does not imply lower immediate whole-block occupancy; coarse chunk placement
and retained metadata/certificates are separate costs. These finite runs provide
no general disk-space bound. Automatic sustained tests separately check actual
generation reuse rather than inferring it from inventory shrinkage.

## Read-only commit cost found during measurement

The first profiled run completed the first three GC cells but spent excessive
time in the 8,191 separate post-GC verification reads. Each read-only MVCC commit
unconditionally bootstrapped publication allocation, repeatedly parsing and
validating the complete selected control inventory. N independent reads over
an N-object baseline therefore repeated whole-baseline metadata work. The run
was terminated and its partial ledger retained as development evidence, not a
successful allocation-profile result.

The MVCC read-only predicate now runs before publication bootstrap. Its exact
existing no-writes/no-staged-objects/no-staged-payload test is unchanged.
Read-only commits still acquire the user-region permit, validate reads and
perform terminal cleanup. Every publication path still bootstraps before its
outer commit permit. This improves read-only validation overhead; it does not
claim to accelerate GC's historical edge scan. The verifier still performs all
separate head reads, so the rerun does not hide that cost by reducing coverage.

## Qualification and continuing work

Full offline library qualification: **1,988 default** and **2,138 MVCC** tests
passed, zero failed; 16 and 18 standalone opt-in/subprocess entries ignored.
Parent tests explicitly exercise the corresponding crash children.

The automatic tests cover sustained non-idempotent increments and storage
generation reuse, latest values/reopen, reference results in typed/dynamic calls,
nested callbacks, post-call mapping faults, explicit idle polling, pinned-source
backpressure/release, unmet-watermark hold/reconfiguration and three actual
process exits at automatically published checkpoints. Those exits bypass Store
destructors; they do not simulate device power loss.

Runtime commands, logs, measurements and compiled-source bindings are preserved
in the [evidence ledger](gc-evidence/2026-11-04-automatic-gc-runtime/runs.json).
The [meeting checklist](2026-11-02-persistent-gc-next-phase-plan.md) remains the
continuing task record. Broader workloads, hard latency/resource guarantees,
exact obsolete/staged/replayed-work counters and final-copy performance remain
follow-up work. Original Wasmtime/WasmGC collector algorithms remain untouched.


The [November 9 follow-up](2026-11-09-gc-control-packing-results.md) separates
exclusive phase costs and qualifies packing complete control proofs into main-log
records. It records newer full-suite counts, unchanged persistence ordering,
32 finite model outcomes and matched before/after measurements. The measurements
above remain the original November 4 evidence; copy-path cost and broader replay
qualification continue in the meeting checklist.
