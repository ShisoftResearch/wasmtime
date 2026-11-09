# Persistent GC: completion of the meeting follow-up

All five remaining work items are complete: late-cycle recovery, scoped native
replay and discarded-trace accounting, physical protection/retirement and failed
image accounting, larger instrumented release workloads, and the coherent
[Eliot design document](persistent-gc-design-for-eliot.md).

This batch adds observations, fixtures and their strict v4 ledger auditor,
and fixes a deep-graph promotion bug found by the larger release trial. It
changes no durable GC format, admission or retirement authority,
object identity, full-RAM object table, scan recovery, or original Wasmtime GC
algorithm. Existing TLA+ evidence remains applicable to the unchanged protocol;
the frozen relocation evidence verifier again checks its 32 recorded expected
outcomes. These are reused results, not new model-checking runs or a proof of
the Rust implementation.

## Runtime qualification

| Feature set | Passed | Failed | Ignored |
| --- | --- | --- | --- |
| Default | 2040 | 0 | 16 |
| `transaction-mvcc` | 2191 | 0 | 18 |

The separately invoked ignored native harness runs eight final matrices on
fresh ext4 mapped files. Each graph has a chain, shared cycle or reference-array
shape, an independently learned exact identity inventory and a complete guest
value/edge/alias oracle. The two arms use independent files. Release runs have
no crash cuts: their arms are repeated workloads, not interrupted comparisons.
`ARRAY_LEN` applies to the largearray case; chain/shared-cycle arrays have two
slots. Release rows below use the actual slot count for each shape.

| Run | Configured nodes / ARRAY_LEN | Build / execution | Graphs | Mark / batch / phase / failed-open exits | Cold opens |
| --- | --- | --- | --- | --- | --- |
| late-array-mvcc | 128 / 8192 | debug, MVCC/open marking | largearray | 4 / 4 / 0 / 1 | 22 |
| late-graphs-mvcc | 128 / 8192 | debug, MVCC/open marking | chain, shared-cycle | 8 / 8 / 0 / 2 | 44 |
| phase-boundaries-mvcc | 128 / 8192 | debug, MVCC/open marking | shared-cycle | 2 / 2 / 4 / 0 | 20 |
| late-array-default | 128 / 8192 | debug, exclusive | largearray | 4 / 4 / 0 / 1 | 22 |
| late-graphs-default | 128 / 8192 | debug, exclusive | chain, shared-cycle | 8 / 8 / 0 / 2 | 44 |
| normal-release-512 | 512 / 8192 | release, exclusive | chain, shared-cycle, largearray | 0 / 0 / 0 / 0 | 42 |
| normal-release-4096 | 4096 / 32768 | release, exclusive | chain, shared-cycle, largearray | 0 / 0 / 0 / 0 | 42 |
| normal-release-interleaved-16384 | 16384 / 131072 | release, MVCC/open marking | largearray | 0 / 0 / 0 / 0 | 14 |

Across the eight matrices: **26 committed-mark exits, 26 failed-checkpoint exits, 4 exclusive-phase exits, 6 pending-publication setup exits, 6 interrupted-open exits, 250 successful cold opens and 112 final cold verifications; 36 committed changes and 36 abort attempts**. Every final inventory, payload,
root, alias and generation-reuse assertion passes. Interleaved fixtures admit
new commits after cold recovery under the same retained E, and check a trapping
abort after every committed rewrite/reference move/allocation.

Marking exits now require a configured amount of *committed* forward work.
The 8,192-slot array exits at work 2,048, 4,096, 6,144 and 8,192. Its durable
pending-object cursor takes values 1,532, 3,580, 5,628 and 7,676 for the
same object. These are the retained adapter's logical field/element ordinals;
the generic collector treats its adapter's cursor as opaque. The final MVCC cut is **94.06% of 8,709 observed unique work units**;
it still has pending work. The fraction uses the completed single-view trace,
not an assumed object count. Default and MVCC runs both verify the durable
checkpoint on the next cold open.
Chains and shared cycles exit at work 120, 240, 360 and 480, reaching
**92.49% of their 519-unit fixed-view trace** while work remains pending.

A separate shared-cycle matrix exits during closing, after the complete F seal,
after actual relocation, and after the first physical retirement. Admission is
closed at all four cuts. Recovery preserves latest application values and
eventually completes. After C replaces covered history, a new cycle/view is
legitimate; its work is not merged into the original E to fabricate progress.

## Deep graph publication fix

The first 4,096-node release seed overflowed the host stack before GC began.
A debugger backtrace identified recursion through transactional promotion,
payload rewriting and child promotion. The final implementation uses explicit
heap work frames instead. It reserves identities before visiting children,
preserves cycles/aliases and finalizes payloads after their children; the same
promotion attempt still restores staged state and frees new reservations on
failure. Deep success and failed-child rollback/retry regressions accompany the
fix. This changes our transactional promotion traversal, not original WasmGC
collector algorithms or durable GC ordering. The original failed run and all
superseded measurements remain archived. Final suites and matrices are rerun
against the repaired source window.

## Replay and repeated tracing

The default-off native observer propagates an explicit token into regional,
stream, classification and materialization workers. It counts successful bulk,
addressed and committed-cursor entry retrievals, including successful retrievals
before a later failure. Full physical identities partition visits into unique
and repeated entries within each open. Separate counters record validation,
application commit visits, publication/winner/nonobject reduction, hydration and
materialization attempts/successes. Visits are not unique transactions.

The trace observer records accepted logical work intervals keyed by the full
immutable view and epoch. Unions across disjoint terminal child scopes separate
forward work from repeats. Failed batches preserve the selected checkpoint but
can execute work that is discarded and must run again.

| Interrupted run / graph | Retrieved entries | Repeated entry visits | Unique / repeated logical work | Failed / revisited work |
| --- | --- | --- | --- | --- |
| late-array-mvcc / largearray | 35,307 | 26,593 | 8,709 / 32 | 32 / 32 |
| late-graphs-mvcc / chain | 22,295 | 19,425 | 519 / 32 | 32 / 32 |
| late-graphs-mvcc / shared-cycle | 22,295 | 19,425 | 519 / 32 | 32 / 32 |
| late-array-default / largearray | 34,563 | 25,932 | 8,709 / 32 | 32 / 32 |
| late-graphs-default / chain | 21,551 | 18,764 | 519 / 32 | 32 / 32 |
| late-graphs-default / shared-cycle | 21,551 | 18,764 | 519 / 32 | 32 / 32 |

Native entry visits sum successful opens across all cycles; logical work covers
the primary cycle. Failed-open observations remain separate in the JSON.

All **208 accepted units from failed checkpoint attempts are
observed again in subsequent drives**. Native entry reads, PGC addressed-page
reads, and accepted graph work are different metrics. The failed-open fixture
fails early at an actual pending-publication fence; zero entry visits there do
not imply that the open performed no work. Focused native tests also preserve
work before read/validation errors and work completed by sibling workers.

These observations exclude headers/nonentry I/O, work outside the explicit
interval, unpropagated threads, original GC graph tracing, callback errors,
yielding callbacks and partial decoding CPU as labeled. Broad global totals in
`snapshot.unavailable` remain null; separately scoped v4 counters do not claim
those global quantities. The corresponding full protection closure, all replay CPU and rejected/yielded
callback work are not inferred from those scoped counters.

## Physical protection and failed-attempt bytes

The read-only native census holds the real host-boundary interlock and scans
active/sealed payload extents. It observes current resident source versions,
protected E versions, selected PGC dependencies, selected C seal/carrier/copy
closure, uncovered LPs and the source/reader/intent registry. Its PGC closure
walk uses the actual selected native manifest, visits each known page once,
and keeps missing/opaque dependencies explicitly unknown. A RAM index that
outlives E protection is not used to dereference an already retired source.

Record bytes partition into directly protected, proven obsolete but protected,
unknown and proven reclaimable. Headers, unused capacity and unparsed residual
are separate. Cause sets overlap and cannot be added. A current resident winner
is not a fresh graph-reachability result. Mixed live/dead chunks cannot be
reclaimed merely because some bytes are obsolete.

Fine-cause capture reports `exact:false`: unselected/in-progress control and
layout/nonobject history can remain conservatively protected or unknown.
Unreferenced is never treated as garbage. Existing retirement-path observations
provide an independent exact count of confirmed retired physical extents,
deduplicated by incarnation, region, chunk and generation. Refused, blocked or
uncertain operations do not count as retired. Tests check actual source leases,
clones, cross-generation overlap, intent capacity, release, retirement and reuse.

| Second arm / graph | Peak directly protected KiB | Peak unknown MiB | Confirmed retired MiB / extents, primary | Reused block keys, all cycles |
| --- | --- | --- | --- | --- |
| late-array-mvcc / largearray | 537.8 | 52.31 | 35.0 / 70 | 77 |
| late-graphs-mvcc / chain | 57.9 | 3.39 | 9.5 / 19 | 24 |
| late-graphs-mvcc / shared-cycle | 57.9 | 3.39 | 9.5 / 19 | 24 |
| phase-boundaries-mvcc / shared-cycle | 57.7 | 6.75 | 16.0 / 32 | 12 |
| late-array-default / largearray | 377.2 | 52.23 | 30.5 / 61 | 68 |
| late-graphs-default / chain | 57.2 | 3.33 | 5.5 / 11 | 18 |
| late-graphs-default / shared-cycle | 57.2 | 3.33 | 5.5 / 11 | 18 |
| normal-release-512 / chain | 117.3 | 0.32 | 4.0 / 8 | 15 |
| normal-release-512 / shared-cycle | 117.3 | 0.32 | 4.0 / 8 | 15 |
| normal-release-512 / largearray | 437.2 | 0.32 | 4.0 / 8 | 15 |
| normal-release-4096 / chain | 929.3 | 2.57 | 5.0 / 10 | 19 |
| normal-release-4096 / shared-cycle | 929.3 | 2.57 | 5.0 / 10 | 19 |
| normal-release-4096 / largearray | 2209.2 | 1.33 | 6.5 / 11 | 19 |
| normal-release-interleaved-16384 / largearray | 11572.9 | 9.97 | 31.5 / 33 | 42 |

The failed-attempt fixture compares validated physical PGC images and their
publications before/after an isolated append-only failed call. It attributes
**671,060 bytes** to the failed attempts: published **0**,
unpublished **671,060**, publication-unknown **0**.
The selected checkpoint and application state stay unchanged. These byte counts
exclude allocator headers and non-PGC/copy images; unpublished does not mean
immediately reclaimable. Separate fault tests exercise lost acknowledgment where
the native selected root advances despite a stale writer RAM root.

Every final arm has zero validated PGC history-record bytes and zero PGC log
entries. An empty append extent retains its 28-byte header and native block.
Every arm demonstrates physical generation reuse. That is record reclamation
and reusable capacity, not filesystem truncation or a universal space bound.

## Release operating observations

The first large trial reached the fixture's 200,000-call guard. A smaller
131,072-slot diagnostic recorded complete tracing, an acknowledged F seal and
ongoing reclamation at its deliberately smaller guard. The 4,096-node matrix
already requires roughly 58,000–91,000 one-slice calls per primary cycle.
The final largest trial therefore allows one million driver calls while keeping
the public GC budgets unchanged. Exhaustion now saves its checkpoint, accepted
trace and retirement evidence before failing; it never becomes an audited
successful ledger. Actual successful call counts are reported below.

All release runs use 64 KiB/1,024-work slices, configured `slices_per_batch=8`
and 16,384 metadata work: the public defaults with `max_slices=Some(1)` to return
at host opportunities. They use two later reuse cycles. The 512/4,096-node
matrices run all three shapes in exclusive mode; the 16,384-node/131,072-slot
array admits four commits and four abort attempts per arm during marking.

U / I below denotes the first / second independent no-cut arm. A native block is 512 KiB.

| Nodes / slots / graph | GC seconds U / I | GC calls U / I | Max GC call ms U / I | Sampled peak blocks, all cycles U / I | Successful metadata payload MiB U / I | Reused keys U / I |
| --- | --- | --- | --- | --- | --- | --- |
| 512 / 2 / chain | 1.123 / 1.132 | 7,763 / 7,763 | 14.02 / 13.99 | 13 / 13 | 0.07 / 0.07 | 15 / 15 |
| 512 / 2 / shared-cycle | 1.109 / 1.130 | 7,763 / 7,763 | 15.08 / 14.11 | 13 / 13 | 0.07 / 0.07 | 15 / 15 |
| 512 / 8192 / largearray | 1.167 / 1.184 | 7,891 / 7,891 | 14.14 / 14.15 | 13 / 13 | 0.07 / 0.07 | 15 / 15 |
| 4096 / 2 / chain | 8.174 / 8.188 | 58,155 / 58,155 | 34.33 / 31.39 | 17 / 17 | 0.42 / 0.42 | 19 / 19 |
| 4096 / 2 / shared-cycle | 8.200 / 8.177 | 58,155 / 58,155 | 30.31 / 31.43 | 17 / 17 | 0.42 / 0.42 | 19 / 19 |
| 4096 / 32768 / largearray | 10.652 / 10.650 | 91,446 / 91,446 | 77.37 / 78.66 | 13 / 13 | 0.47 / 0.47 | 19 / 19 |
| 16384 / 131072 / largearray | 51.171 / 51.535 | 514,997 / 514,997 | 121.44 / 118.16 | 61 / 61 | 1.84 / 1.84 | 42 / 42 |

Times are observed instrumented API durations. Separately scheduled physical
censuses/oracles/ledger synchronization, compiler and process setup are outside
those API timers. Native/trace/retirement hooks inside an API do add overhead.
The OS page cache may be warm; no device traffic or general production-throughput
claim follows. Peak occupied blocks/history categories are independent sampled
maxima; they are not instantaneous bounds or an additive decomposition of one
moment. Whole-driver time includes diagnostics and is preserved separately.

The largest sampled normal-budget occupancy is 61 payload blocks (30.5 MiB) in a 512-block mapping with four metadata blocks. All tested cycles finish, reclaim history and demonstrate reuse without a capacity error. **Keep the existing end-of-cycle history retirement.** These finite runs do not justify adding mid-mark trimming, another persistent directory or a second log. Revisit the decision if a representative workload actually exhausts space; the samples do not establish an endless-writer guarantee.

Historical component RAM/allocation and exclusive-copy/control studies remain
linked from the design document. This batch does not invent component RSS or
device-write totals from logical payload counters. E, the resident table and
recovery working sets remain ordinary RAM structures without a new default cap,
cache, spill path or persistent address directory.

## Evidence and review

The strict v4 auditor checks completed child schedules, late checkpoints and
cursors, value/identity oracles, history/protection byte partitions, failed-image
identity deltas, trace interval unions, native counter balances, actual
retirement events and generation reuse. **63 checks pass with no skips**, using
an actual complete phase ledger, including controls that deliberately corrupt
valid input. The current tool has no older-schema compatibility reader.

The [frozen archive](gc-evidence/2026-11-09-autopilot-completion/runs.json)
preserves commands/settings, raw logs/ledgers, audit results, controls and final
compiled-input/binary bindings. Development compile/fixture failures, a stopped
costly diagnostic run, and an erroneous audit invocation are retained as
nonqualification. All logs/ledgers are compressed without changing their bytes.
Final default/debug, MVCC/debug and MVCC/release groups each share a recorded
binary and compiled-input content hashes. These bind Wasmtime lib-test inputs,
not a hermetic rebuild of every dependency.

Recheck artifact integrity and reproduce all eight final audits plus the
historical control-input audit without native files or executables:

```sh
python3 docs/shisoft/gc-evidence/2026-11-09-autopilot-completion/verify_evidence.py
```

Optional current-source comparison:

```sh
python3 docs/shisoft/gc-evidence/2026-11-09-autopilot-completion/verify_evidence.py \
  --current-source-root .
```

This is finite software qualification with explicit supported roots/admission
and progress assumptions. Process exits and injected mapped-file errors do not
establish hardware power-loss behavior, TB-scale capacity, bounded pauses,
unbounded failure tolerance or a machine-checked refinement of Rust. The
[continuous meeting checklist](2026-11-02-persistent-gc-next-phase-plan.md)
records completed required work and separately deferred optional experiments.

Implementation/test tooling: `d82fb88066`; iterative promotion fix: `b853d38bb9`;
final source with exhaustion diagnostics: `ca66da6b46`. Results, archive and the meeting
checklist are committed separately.
