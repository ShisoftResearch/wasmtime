# Persistent GC: plan for transaction interleaving and autonomous maintenance

Date: 2026-11-02. Updated: 2026-11-04. Status: first design/model/measurement
batch verified; runtime interleaving remains to be implemented.

Implementation baseline: `8a7e9d98d9b8d046ddf3a1340e5e997795cb132e`, the verified
quiescent collector. Work resumed in
`/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving`, branch
`gc/interleaving-2026-11-04`, from consolidated commit `70142b8eda`, which
preserves that collector and the later meeting material. Unrelated changes in
the main checkout are preserved.

This plan follows the October 28 meeting and extends the completed quiescent
prototype. It does not invalidate its earlier tests or claim those tests establish
the correctness of the proposed interleaving mode.

## Progress as of November 4

The [algorithm contract](2026-11-04-gc-interleaving-design.md) defines a retained
start view, protection for every post-start committed object publication, and a
final exclusive cut that preserves the latest application values. Ten bounded
TLA+/graph-oracle checks matched their expected outcomes, including failure
controls for ragged reads, promotion below the birth frontier, stale copies,
split checkpoints and protection loss on process restart.

The [first-batch report](2026-11-04-gc-first-batch-results.md) records passing
default/MVCC real-file runs for chains, shared cycles and a 4,096-slot array.
Each interrupted case completed after eight committed-mark exits, eight failed
checkpoint attempts followed by exit, and a separate interrupted recovery.
Both builds also passed 17 existing public GC regressions. Raw ledgers and
source-bound results are preserved with that report.

For this finite workload, defer mid-cycle history retirement: interrupted
marking completed within the tested storage envelope and subsequent cycles
reused physical blocks. Exact dependency-closure, obsolete/staged-byte and
replayed-work counters remain unavailable; the report distinguishes them from
measured occupancy and timing. Larger workloads may reopen the decision.

**Next is stage 3:** implement and recover the retained logical graph view,
initially keeping admission exclusive. Stage 4 opens admission between marking
increments only after version, root and publication protections work. Stage 5
adds automatic scheduling. The production collector still requires quiescence;
neither the model nor the measurements implement online collection.

## Meeting work checklist

This is the checklist for the October 28 meeting, rather than a list of tests
already passed. The [meeting follow-up](2026-10-28-gc-meeting-follow-up.md)
links the transcript and distinguishes Eliot's requests, exploratory suggestions
and our selected operating goal. The first-batch results report is evidence for
some entries, not a replacement for this checklist.

| Meeting item and recording time | Current status | Work and completion evidence |
| --- | --- | --- |
| Explain the algorithm, abstractions and data structures; 1:15:46–1:24:49 | Candidate contract and pseudocode written; physical representation details still need consolidation | Complete one reviewable design linking each abstraction to RAM state, durable records, operations and recovery. Explain the choices and separately argue safety, termination and eventual reclamation. |
| Distinguish object contents, publication records, RAM tables and recovery; 27:32–33:44 | Existing append/version and scan-rebuild implementation; explanation needs to accompany the new protocol | Document normal commit, abort and crash reconstruction with one example. State which durable record selects a committed version and how E and F use that evidence. |
| Treat increments as durable maintenance transactions; 23:33–26:21 | Existing batched protocol; new interleaving rules designed only | Keep discovery and cursor progress together. Preserve dependency-before-publication and authority-before-reuse ordering through the new view/finalization format, with focused failure/restart tests. |
| Reconstruct marked, pending and scanned work; 40:29–43:01 | Implemented for quiescent GC and tested across interruptions | Bind the checkpoint and partial-object cursor to E; recover the same graph version after newer application commits. A literal per-object worklist log is not required. |
| Make tracing safe across reference moves and decide read protection; 43:56–57:58 | Bounded logical candidate checked; runtime view and root coverage remain | Implement retained E reads, version/evidence retention, PostE publication protection and a complete root/API audit. Test moved references, host handoffs, volatile bridges, promotion, allocations and aborts. Add read protection only where the actual API requires it. |
| Establish operating goal; 58:35–1:03:38 | We selected one-Store MVCC transactions between host-boundary increments | After retained-view tests pass, open admission during marking and preserve latest F values at exclusive finalization. Demonstrate application progress, completion and recovery. Autonomous scheduling is our follow-on goal, not an online algorithm prescribed by Eliot. |
| Measure long-cycle retained history; 38:14–40:29 | Finite real-file comparison passed; exact obsolete/staged bytes and replay work remain unmeasured | Extend measurements alongside the implemented mode to report version retention, occupancy, recovery cost and final reuse. Add missing counters where needed for the storage decision. Defer mid-cycle history retirement unless measured pressure justifies it. |
| Explain persistent types/layouts and module binding; 1:09:26–1:14:34 | Existing layout IDs, registry and reopen binding; detailed design coverage remains | Document object headers, scalar/reference field layouts, array lengths, durable layout lifetime, and module/runtime type-to-store mapping. Verify reopen and tracing with the supported types and storage layouts. |
| Keep the resident mark/object-table approach; 35:35–37:03 | Established architecture | Preserve full-RAM tables and scan recovery while implementing the view. No new persistent address directory or default memory cap is needed. |
| Consider mark-byte placement/locality; 1:04:07–1:08:46 | Optional experiment, deferred | Benchmark only after the working algorithm exposes a reason to optimize. This is not a correctness blocker or a mandatory representation change. |

## Immediate next batch: retained graph view

Implement stage 3 in the existing worktree. Keep production admission exclusive
through this batch. Use focused storage/MVCC-layer tests to exercise later
commits without prematurely enabling the public interleaving mode.

1. Define the exact durable E cut using existing publication evidence. Trace the
   object/root commit and scan-recovery paths; specify which bodies, layouts and
   commit evidence must survive. Add format fields only for facts not already
   recoverable from committed records.
2. Implement historical lookup and retention. `PagedRuntimeGraph` in
   `crates/wasmtime/src/runtime/transaction/state.rs` currently ignores its view
   argument; the GC path also invokes full MVCC rebase. Make view reads select
   E and make pruning/rebase respect an active view, while preserving the
   existing quiescent behavior.
3. Recover E and the matching version index by scanning retained storage. Keep
   partial-array cursors tied to the selected version. Release view protections
   only after durable cycle replacement and independent reader protections
   permit it.
4. Verify a graph at E, commit changed fields/edges and an array afterward, and
   check that E reads remain unchanged while current reads see the new values.
   Check an abort, cold recovery, a resumed partial array and eventual release
   of old versions. Run the affected default/MVCC regressions sequentially.
5. Update the design's concrete state/record/type mapping and result ledger.
   Record implementation gaps found by the root/publication audit as explicit
   prerequisites for stage 4.

The completion criterion is a working, recoverable historical graph view with
passing focused tests, not merely a new view identifier or retained physical
leases. The following batch installs commit/root protection and finalization
authority before opening application admission between marking calls.

## Target and limits

The first target is one Store running application transactions **between GC
increments**. Each GC increment runs at an existing quiescent host boundary;
application execution finishes before the next increment starts. Marking can
span many transactions. Final copying/publication/reclamation may initially
require an exclusive interval whose duration is measured and reported.

This improves availability without immediately requiring a simultaneous marker,
multiple attached Stores, collection inside live Wasm frames, or a hard bound on
every pause. Those are separate extensions. The existing collector already runs
in-process; avoiding reboot is not the missing mechanism.

Keep these established choices:

- Stable ObjectIds and aliases through movement; no relocation-driven stack
  rewriting or ObjectId renumbering.
- A fully resident object table and recovery by scanning durable storage.
- Batched GC state and commit decisions in the existing main log.
- No additional persistent object-address directory, radix address directory,
  default GC/recovery RAM cap, or spill subsystem.
- No backward-compatibility readers or migration machinery for a changed
  prototype storage format.
- No changes to the original Wasmtime/WasmGC collector algorithms.

Use the current quiescent collector as a reference mode. Start the interleaving
implementation with MVCC; keep the existing default/quiescent configuration
working. A non-MVCC interleaving protocol is outside the first delivery.

## Sequence and deliverables

| Stage | Deliverable | Completion check |
| --- | --- | --- |
| 1. Define the algorithm | A short design, state table, pseudocode and small correctness model | The graph-view, publication, root protection and recovery rules are explicit; the ordinary reference-move example is handled. |
| 2. Measure interrupted-cycle storage | A focused repeated-restart workload and retained-history ledger | We know how unfinished marking affects occupied space, replay work and completion. Decide whether mid-cycle retirement is needed. |
| 3. Retain and recover a GC view | Actual historical graph reads and durable version protection | A fixed GC view survives application commits, aborts and restart without losing its required records. Admission remains exclusive until stage 4. |
| 4. Interleave transactions and marking | An explicitly selected MVCC mode | Application transactions successfully execute between incomplete GC calls; values, identity, reachability and recovery remain correct. |
| 5. Schedule maintenance automatically | Host-boundary scheduling, triggers, reserves and progress reporting | Ordinary workloads make GC progress and reclaim storage without manual GC calls; space pressure has defined behavior. |
| 6. Qualify and document | Results for the supported interleaving mode and updated API/design documents | Core tests, repeated crash/recovery cases, both supported file layouts and the quiescent regressions pass. Report pauses and retention honestly. |

Stages 1 and 2 can proceed independently. Stage 3 depends on the stage 1
algorithm. Stage 4 depends on stage 3. Stage 5 follows a working interleaving
mode. Focused tests accompany each implementation change; stage 6 verifies the
integrated result rather than postponing correctness work until the end.

## 1. Define the algorithm before changing admission

Write the document Eliot requested: abstractions, RAM and durable state, log
contents, operations, update rules, rationale and pseudocode. Keep it short
enough to discuss and trace by hand.

Define at least:

| State | Required meaning |
| --- | --- |
| Cycle identity and view `E` | Which committed object contents the trace observes and how that view is reconstructed after restart. |
| Root set and new root admission | Persistent roots, transactional globals, host handles and volatile-to-persistent bridges; distinguish runtime liveness from restart liveness. |
| `Marked`, `Scanned`, pending work | Discovery, incomplete scans and completion; pending work may be derived rather than stored as a literal queue. |
| Per-object cursor | Which reference fields or array elements were already processed and which version that cursor describes. |
| Protected publications | Versions, allocations, first persistence/promotions and root handoffs that cannot be reclaimed this cycle. |
| Working versus committed progress | Which updates may be repeated after a crash and which checkpoint authorizes recovery. |
| Required physical evidence | Object bodies, commit evidence, layouts, GC pages and unresolved publications still needed by tracing, readers or recovery. |
| Admission and final publication cut | When transactions may run and when exclusive access is required. |

The preferred first candidate is a **fixed, retained MVCC view for one cycle**.
Evaluate it against the meeting's latest-committed/ragged-view proposal. This is
an engineering recommendation to check, not an algorithm already proved in the
meeting or implemented by the current MVCC feature.

Do not assume a volatile timestamp alone identifies a recoverable view. Specify
the durable commit frontier/epoch and retained evidence needed to reconstruct
it. Reuse committed publication records where they suffice. If ordering facts
are missing, add the minimum required information rather than persist a second
ObjectId-to-address table.

Specify operations for starting a cycle, discovering an object, scanning part of
an object, admitting a root/publication, publishing a batch, recovering, closing
the cycle and reclaiming storage. Marking children and advancing their parent's
scan cursor must become durable together. Publication persists dependencies
before its commit decision; destructive reuse follows durable authorization.

Resolve whether reads require extra protection from this chosen protocol.
Do not add universal read logging merely because it was suggested as a possibility.

Use a small TLA+ model and executable graph oracle for normal cases:

1. GC scans B, then a transaction moves X from `A.next` to `B.next`, then GC
   scans A. X must remain protected.
2. A root is removed while a usable host/transactional reference remains, or
   a new root is installed between increments.
3. A new allocation or a previously volatile object becomes persistent and
   references an older object. Promotion may involve an identity below the
   cycle's allocation frontier; protection cannot rely only on new IDs.
4. An update aborts or GC crashes before/after a committed progress batch.
5. An object is updated after the GC view was captured; relocation must not
   replace the newer application value with the older GC-view value.

State separate arguments for safety, cycle termination, and eventual reclamation
of objects that remain garbage once their protections end. Keep the model small
and reuse existing fault hooks; do not expand into a general corruption matrix.

## 2. Measure unfinished-cycle log retention

Extend the existing repeated-process-exit workload to cover a deliberately long
marking cycle, repeated interruptions around progress publication, recovery, and
eventual completion. Include an interruption during recovery. A controlled process
exit after a GC call and a crash inside recovery are different test cases.

Use a chain, a shared/cyclic graph and a large reference array on actual files.
Keep expected object values, graph edges and identities in a small independent
oracle. Existing clean reopen rounds remain useful, but count them separately
from abrupt process exits and injected I/O failures.

Record per restart:

- Committed mark/cursor progress and work repeated during recovery.
- Bytes reachable from the selected GC checkpoint.
- Retained obsolete GC history and staged/abandoned page images, distinguishing
  exact counters from estimates where necessary.
- Occupied/free storage, recovery time and time until the cycle completes.
- Storage reclaimed after completion and subsequent physical generation reuse.

Run an uninterrupted comparison and allow the interrupted run to finish. The
test must check both recovery correctness and that the retained history is
eventually reclaimed where eligible. This does not promise bounded storage
under an unlimited sequence of crashes that prevents progress.

**Decision:** if the measured retained history threatens the available working
space or recovery cost, implement mid-cycle checkpoint retirement. Otherwise
record the result and proceed without adding that mechanism yet. Do not change
the chosen RAM architecture to solve a physical log-retention question.

If retirement is needed, start at a stable, committed batch boundary. Preserve
the checkpoint's entire dependency closure, including shared older pages and
root/frontier context, plus recovery, reader and unresolved-publication needs.
A newer manifest does not make every older page disposable. Publish sufficient
replacement/retirement authority before reclaiming covered history, and reuse
the existing generation-checked retirement machinery.

The added retirement protocol needs a small TLA+ checkpoint/reclaim/restart model
and focused real-file tests before being enabled. Keep its records in the main
log; it does not require another journal or an object-address directory.

## 3. Retain and recover a real GC graph view

Implement the stage 1 graph-view contract while keeping quiescent admission
in place initially. This isolates version/recovery correctness from interleaving.

- Make the graph adapter actually use its view when reading object contents.
- Retain the required logical versions and their bodies, commit evidence and
  layouts. Physical source leases alone do not define historical graph reads.
- Prevent normal pruning/rebase from deleting history needed by the GC view or
  by active application readers. Replace the current unconditional GC rebase
  behavior where the new mode requires retention.
- Reconstruct the view and any required RAM version indexes from scan recovery
  without a separately persisted full object-location directory.
- Preserve types, array cursors, aliases and the distinction between host-only
  liveness and persistent roots.
- Add only root/publication/read facts that the chosen correctness argument
  needs and existing durable application records cannot supply.

Completion check: read the same protected graph after later commits and aborts,
and again after process restart. Verify that a cursor still names the correct
version. Show that versions become eligible for release when the cycle and
application protections end.

## 4. Permit transactions between marking increments

Separate “a durable GC cycle exists” from “application admission is closed.”
The current pending flag conflates these. Open admission only in phases covered
by the new protocol, after all its required protection hooks are installed.

Initially retain one attached Store and existing host-boundary execution:
application transactions finish before a GC call starts. No parallel marking
or suspended guest-frame root enumeration is required for this step.

Required behavior:

- Application commits between incomplete GC calls preserve the protected view
  and record/establish the required new-root, allocation, promotion and version
  protections.
- New work does not make the cycle chase an endlessly moving target; define
  which allocations can wait for the next cycle and how their old targets stay safe.
- Recovery accepts permitted post-start application commits using the new view
  contract. Replace the old unchanged-application-frontier requirement only
  when the new evidence is implemented and checked.
- An exclusive final interval closes the root/publication cut and establishes
  complete recovery authority. Copying and retirement may remain exclusive in
  the first version. If later made nonexclusive, they require conditional
  source/version validation rather than unconditional installation.
- Release logical-version and physical protections only when every relevant
  GC, reader and recovery dependency permits it.

Completion check: a test explicitly demonstrates an application transaction
succeeding while GC reports incomplete, followed by correct collection and cold
recovery. Cover the reference move, root handoff, promotion, new-to-old edges,
aborts, aliases and cycles. A read-only transaction holding a usable reference
must not lose it. Run the fixed graph oracle against each supported interleaving.

Report the maximum measured pause, including the exclusive final interval.
Do not describe incremental marking as a bound on the entire API call or cycle.

## 5. Add autonomous scheduling and space policy

Once interleaving works, drive it from existing host/transaction boundaries.
Choose thresholds from the measurements; exact numbers are configuration and
measurement decisions, not requirements invented by this plan.

- Trigger a cycle from allocation/storage pressure or an explicit request.
- Advance one active cycle with configurable work and durability batch budgets.
- Preserve enough free space for copying and checkpoint/publication work; start
  maintenance before reserve exhaustion. Retain checked refusal/backpressure
  when there is insufficient safe working space.
- Expose current phase, pending work, protected/retained bytes, reclaimed space,
  pause duration and the reason work is deferred.
- Keep maintenance failures observable and retryable. Do not recursively start
  another GC while handling a failed publication or active cycle.

Completion check: an ordinary sustained application workload makes progress,
triggers GC without manual calls, completes cycles and reuses storage. Check a
temporarily pinned source, low free space and restart, then demonstrate progress
after the protection or pressure clears. No hard real-time guarantee is claimed.

## 6. Integrated qualification and documentation

Use the existing tests and observers rather than build another framework.

- Keep default/quiescent and MVCC library regressions green after runtime changes.
- Exercise the interleaving mode with actual file and multi-region storage,
  large records, sparse IDs, persistent/transactional globals, volatile bridges,
  identity and permission behavior, abort and later promotion.
- Combine ordinary application updates with GC increments, repeated crashes
  around committed progress and final publication, interrupted recovery, and
  eventual storage reclamation. Retain exact seeds, phase cut points and a
  per-case result ledger.
- Compare logical graph results with the reference collector. Conservative
  retention until a later cycle is permitted only where the design says so;
  verify eventual reclamation after protections end.
- Measure total cycle time, application progress, largest maintenance pause,
  version retention, peak requested allocations, GC-log occupancy, recovery work,
  writes/flushes and physical reuse. Keep process RSS, mapped capacity and device
  traffic separate; preserve the existing uncapped RAM choice.
- Update public API comments that still describe the removed directory and old
  record/region limitations. Document the actual operating modes, persistent
  structures, type binding, log ordering, recovery and scheduling behavior.

Completion means the selected one-Store MVCC interleaving mode is usable and
tested, its remaining exclusive intervals and resource costs are visible, and
its design explains safety and progress. It does not imply multi-Store parallel
GC, stack scanning, arbitrary schema evolution, or a new native WasmGC design.

## First implementation batch

The first batch is deliberately small: restore the baseline worktree, write the
algorithm/state contract, add the normal-reference-move TLA+ model/oracle, and extend
the interrupted-cycle measurement. Use those results to choose the exact view
and history-retirement changes. Do not simply remove the pending-GC admission
check or begin by logging every read.
