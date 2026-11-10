# Persistent GC: plan for transaction interleaving and autonomous maintenance

Date: 2026-11-02. Updated: 2026-11-09. Status: retained-view protocol iterated
and model-checked; the six October 28 GC delivery stages are implemented,
documented and qualified for the supported one-Store mode. The later November 4
specification/thesis follow-up is recorded separately below and remains open.

Implementation baseline: `8a7e9d98d9b8d046ddf3a1340e5e997795cb132e`, the verified
quiescent collector. Work resumed in
`/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving`, branch
`gc/interleaving-2026-11-04`, from consolidated commit `70142b8eda`, which
preserves that collector and the later meeting material. Unrelated changes in
the main checkout are preserved.

This plan follows the October 28 meeting and extends the completed quiescent
prototype. It does not invalidate its earlier tests or claim those tests establish
the correctness of the proposed interleaving mode.

## Later recording follow-up — November 4, reviewed November 9

The completed GC batch followed October 28. Newly transcribed November 4
material adds project/specification/evaluation work beyond that batch; November
2 is unrelated teaching administration. See the
[timestamped recording review](2026-11-09-november-recording-follow-up.md).
The original completed GC checkboxes below remain historical completion records.

- [x] N1a: Specify component boundaries including the single implemented persistent collector, portable operation/ownership contracts, supported combinations and selection times. Add a thin working Wasmtime configuration facade and an interactive interface map. See [component selection](2026-11-09-transaction-component-selection.md) and [contracts](2026-11-09-transaction-component-contracts.md).
- [ ] N1b: Review the component contract and thesis claim with the advisor; confirm the component dimensions and Wasmtime/Virgil scope. The interface delivery does not imply academic agreement.
- [ ] N2: Define and run a matched flexible-versus-specialized comparison, with generated-code evidence and a measurable performance criterion. Existing CC and GC tuning comparisons are not that experiment.
- [ ] N3: Write the persistent simple-transactions extension and module-entity persistence matrix. Reuse current pglobal/type/layout support and explicitly classify unsupported or undecided cases.
- [ ] N4: Resolve the minimal shared-module A+B → A+C store contract: roots, stable type/module identities, tables, functions/code dependencies and loader obligations. Decide semantics before adding encodings or runtime features.
- [ ] N5: Prepare and personally review a concise component-interface/code walkthrough, including actual static versus boxed backend dispatch and concrete duplication/cleanup findings.
- [x] Map November 4's two-transaction reference-loss example to retained E, PostE, registered-root/host handoff and existing model/runtime coverage. The meeting does not mandate adding a deletion log on top of retained versions.

The [component backlog](2026-11-09-transaction-component-backlog.md) holds
replaceability demonstrations, the specialized/flexible evaluation and broader
qualification. The component contract and source map prepare the N5 walkthrough;
the researcher's personal review remains open.

- [x] Decouple interleaved marking from application MVCC, verify retained-E/current-read separation with TLA+, qualify certified and strict-2PL single-version paths, and repair terminal failure handling found by the audit. See [single-version interleaving results](2026-11-09-single-version-gc-interleaving-results.md).

This review changes no runtime code or operating mode. It does not turn a
personal preference for Virgil/Wizard into a mandatory port, require persistent
storage for every module entity, add backward compatibility, or open fully
parallel collection inside live guest frames. Those decisions need an explicit
scope/semantics contract.

## Progress as of November 9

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

**Stages 3 and 4 are implemented:** scan-rebuilt immutable E reads, a durable
exact cut, independent admission/retirement permissions, and latest-F survivor
sealing before cleanup. The supported mode is explicit one-Store MVCC calls at
host boundaries. The [implementation report](2026-11-04-retained-view-implementation-results.md)
records the final runtime tests, actual crash exits and finite observations.
The default collector remains exclusive. **Stage 5 is now implemented** as
opt-in host-boundary scheduling, pressure sampling/hold, observable retryable
errors and idle polling. The [automatic-maintenance report](2026-11-04-automatic-gc-results.md)
records 39 additional expected TLA+ outcomes, runtime tests and E memory/storage
measurements. Broader operating-cost work remains; no hard pause or universal
space-reserve guarantee is claimed.

The [November 9 control-packing report](2026-11-09-gc-control-packing-results.md)
adds exclusive-phase/I/O measurements and model-checked grouping of complete
main-log control proofs. In the finite 8,192-object debug trial, final control
fell from 22.57 s to 0.99 s and exclusive GC API time from 69.82 s to 45.92 s.
Copy preparation/mixed cleaning remain the largest measured exclusive costs;
this is an implementation performance follow-up, not a newly attributed meeting
requirement. Both full library feature sets pass.

The [November 9 relocation-packing report](2026-11-09-gc-relocation-packing-results.md)
adds copy-primitive measurements, model-checked batching of finished relocation
certificates and stabilization of mapped-visible GC counts before recovery uses
them. In its matched 8,192-object debug trial, publication fell from 8,193 to 35
records, publication time from 20.76 s to 0.21 s and exclusive API time from
45.14 s to 24.46 s. Default/MVCC suites pass 2,012/2,162 tests. The largest
individual exclusive call remains about three seconds. Raw copy/finish
operations are unchanged; broader workload and replay measurements remain open.

The [recovery/history follow-up](2026-11-09-gc-recovery-history-results.md)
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

The [autopilot completion report](2026-11-09-gc-autopilot-completion-results.md)
closes the remaining qualification and documentation batch. Default/MVCC suites
pass 2,040/2,191 tests; late array recovery reaches 94.06% of its fixed-view trace;
four exclusive-phase process cuts, scoped native/repeated-work and failed-image
accounting, native protection/actual-retirement observations and larger normal-
budget release runs pass. The [Eliot document](persistent-gc-design-for-eliot.md)
now connects the algorithm, types, layouts, publication and recovery rules.
The report and portable archive distinguish exact scoped measurements from
sampled peaks, conservative unknown causes and unmeasured global quantities.
No new mid-cycle retirement protocol, persistent address directory or memory
bound was added. Optional locality experiments and unsupported parallel modes
remain future extensions, not unfinished required delivery items.

## Autopilot completion batch — November 9

The user authorized autonomous completion of all remaining work items, including
Eliot-facing documentation. This supersedes the earlier documentation deferral.
Protocol changes still require model checking; measurement-only hooks do not
change collector authority. Sol workers handle native replay, protection capture,
audit and documentation; the coordinator owns late cuts, trace accounting,
serial Cargo/release runs, evidence review and local commits.

- [x] Qualify late marking recovery with configurable committed-work advances, durable pending-object cursors, and current-value/identity checks after new commits and aborts.
- [x] Count native log-entry retrieval/replay work across explicit regional and stream workers, including failed opens, with covered sources and exclusions recorded.
- [x] Count accepted graph-work ordinals and prove discarded/repeated same-view work across process restarts, separately from decoder CPU or physical I/O.
- [x] Capture native current/E/control/recovery/reader protections and existing retirement eligibility; reconcile record and whole-extent bytes and attribute isolated failed-attempt images without treating every unreferenced image as garbage.
- [x] Run representative release-build workloads at normal scan/batch budgets; record recovery/GC costs, retained space, completion and physical reuse, and decide whether measured pressure warrants a new retirement protocol.
- [x] Finish the coherent Eliot design/type/layout/log/recovery document with source links, progress arguments, final evidence and precise limitations.
- [x] Reconcile the meeting checklist, verify archived evidence/source bindings and commit the completed local work.

## Meeting work checklist

October 28 batch status (November 9 autopilot): its required qualification,
scoped accounting and Eliot-facing GC documentation are complete. Later November
4 project work is tracked in N1–N5 above. The retained-view protocol has been
implemented after the earlier TLA+ iterations. Keep this checklist as the
continuing task record; a checked model is not an implemented runtime feature.

Protocol qualification now matched **25/25 expected TLA+ outcomes**: twelve
transaction-lifecycle checks and thirteen cutoff/reference-origin/scheduling
checks. These include actual counterexamples for rejected variants, not 25
claims that every variant is safe. The derived protection design passes even
when restart discards its unused RAM protection cache. A separate finite-value
model allows recurring transactions without a transaction-count quota and
exposes starvation unless maintenance gates new host calls.

The selected candidate uses an immutable, scan-rebuilt persistent E source
index alongside the complete current committed inventory. Missing/different
committed record versions identify post-E objects. Retain the required C/suffix
proof and bodies, trace E, then close at F and publish latest-version survivor
authority before releasing dependencies. This does not require GC to retain
ordinary volatile MVCC chains or log every read/commit separately. The runtime
now persists exact E/F cuts, rebuilds the unfiltered inventories,
protects E dependencies through explicit phases, and admits transactions only
during open marking. See the implementation report for source paths and tests.
The original model artifacts below remain historical frozen evidence; they do
not prove the Rust implementation.

Evidence and recorded revisions:
[iteration ledger](gc-evidence/2026-11-04-retained-view/iteration-ledger.json),
[lifecycle model](../../tests/transaction_gc_tla/retained_transactions/README.md),
[cutoff/reference/progress models](../../tests/transaction_gc_tla/retained_cut/README.md).
The models have explicit finite graph/version/crash bounds; their component
composition and the runtime are not machine-checked by this result.

- [x] Preserve the October 28 meeting items and their completion criteria below.
- [x] Check the earlier bounded fixed-view candidate and quiescent interruption workload.
- [x] Check explicit transaction lifecycles, new writers after recovery, E-version/evidence retention and final admission closure in bounded TLA+ models; retain iteration results.
- [x] Review source feasibility and map model assumptions to commit, root and storage-retirement paths; record remaining implementation obligations.
- [x] Enforce retained-source/admission assumptions and test registered persistent, host and volatile promotion paths; preserve the typed-reference API contract and its source audit.
- [x] Implement the retained view and scan recovery, then install the protections needed to open admission.
- [x] Qualify finite application/GC interleaving, crash recovery, current values and eventual survivor reclamation on file and two-region fixtures.
- [x] Add ext4 E capture/prepare/drop measurements at 128/1,024/8,192 objects and fixed-count large-array comparison, separate allocation profiling from timing, and sample closing inventory/Keep payloads.
- [x] Broaden finite recovery workloads: 128-node/8,192-slot exclusive default and MVCC runs; 256-node/16,384-slot MVCC runs with commit/abort/reference updates and allocations across cold recovery; eight marking and eight failed-batch exits per interrupted graph, ancillary failed-open recovery and physical reuse.
- [x] Measure selected PGC metadata closure, other published history and unreferenced images with exact record/tail reconciliation; count addressed GC-record reads/repeats within successful and failed opens. Sample ordinary censuses while keeping mandatory interruption/recovery/terminal snapshots; preserve raw ledgers and auditor controls.
- [x] Qualify late marking and finalization/relocation/retirement recovery; measure labeled native replay visits, accepted/discarded logical trace work, native payload/protection partitions, confirmed physical retirement and isolated failed-attempt PGC image bytes; run larger normal-budget release workloads. Preserve unknown protection causes and unmeasured global totals explicitly; no hard resource/pause guarantee is claimed.
- [x] Add opt-in automatic maintenance for returning host calls, pending recovery before instance setup, explicit idle polling, storage-pressure holds and observable retryable failures; qualify repeated process exits and source-pin release.
- [x] Implementation follow-up: measure exclusive phases and qualify byte-target packing of main-log control proofs with finite TLA+, native fault/retry/cold-reopen tests and matched ext4 measurements (November 9 report).
- [x] Implementation follow-up: measure raw-copy finishing, validation and relocation-publication costs; qualify relocation grouping and visible-count stabilization with 32 expected bounded TLA+ outcomes, native faults/replay tests and matched ext4 trials (November 9 relocation-packing report). Raw-copy persistence operations remain unchanged.
- [x] Finish the Eliot-facing algorithm, identity/lifetime, type/layout, publication/log, recovery and scheduling explanation with safety/progress arguments and source-bound evidence.

This is the checklist for the October 28 meeting, rather than a list of tests
already passed. The [meeting follow-up](2026-10-28-gc-meeting-follow-up.md)
links the transcript and distinguishes Eliot's requests, exploratory suggestions
and our selected operating goal. The first-batch results report is evidence for
some entries, not a replacement for this checklist.

| Meeting item and recording time | Current status | Work and completion evidence |
| --- | --- | --- |
| Explain the algorithm, abstractions and data structures; 1:15:46–1:24:49 | Complete implemented design and source mapping | [Eliot document](persistent-gc-design-for-eliot.md): E/F/C, RAM/durable state, pseudocode, rationale and separate safety, termination and eventual-reclamation arguments. |
| Distinguish object contents, publication records, RAM tables and recovery; 27:32–33:44 | Implemented and documented | The Eliot document explains normal commit, abort, relocation lineage, complete publication evidence and scan reconstruction of current and E versions. |
| Treat increments as durable maintenance transactions; 23:33–26:21 | Implemented exact-cut E progress and latest-F union seal; acknowledgement-loss and crash tests pass | Keep discovery and cursor progress together. Preserve dependency-before-publication and authority-before-reuse ordering through the new view/finalization format, with focused failure/restart tests. |
| Reconstruct marked, pending and scanned work; 40:29–43:01 | Implemented for both modes; E cursor/view rebuild tested after newer writes and repeated process exits | Bind the checkpoint and partial-object cursor to E; recover the same graph version after newer application commits. A literal per-object worklist log is not required. |
| Make tracing safe across reference moves and decide read protection; 43:56–57:58 | Implemented immutable E reads, complete committed-version delta, host handoff and old-ID promotion tests | Implement retained E reads, version/evidence retention, PostE publication protection and a complete root/API audit. Test moved references, host handoffs, volatile bridges, promotion, allocations and aborts. Add read protection only where the actual API requires it. |
| Establish operating goal; 58:35–1:03:38 | One-Store MVCC interleaving and opt-in automatic host-boundary scheduling now work | After retained-view tests pass, open admission during marking and preserve latest F values at exclusive finalization. Demonstrate application progress, completion and recovery. Automatic scheduling now implements our selected operating goal; the meeting did not prescribe that mechanism. |
| Measure long-cycle retained history; 38:14–40:29 | Required finite qualification complete | [Completion report](2026-11-09-gc-autopilot-completion-results.md): late repeated exits, larger release workloads, retained PGC/protection classes, labeled native replay, discarded logical work, exact isolated-attempt images, confirmed retirement and reuse. Unknown causes remain explicit; no mid-mark trimming was justified by these finite runs. |
| Explain persistent types/layouts and module binding; 1:09:26–1:14:34 | Existing implementation and detailed design complete | Eliot document maps object/array headers, durable layout IDs and trace slots, module manifest/namespace checks and runtime rebinding to the source and existing full-suite coverage. |
| Keep the resident mark/object-table approach; 35:35–37:03 | Established architecture | Preserve full-RAM tables and scan recovery while implementing the view. No new persistent address directory or default memory cap is needed. |
| Consider mark-byte placement/locality; 1:04:07–1:08:46 | Optional experiment, deferred | Benchmark only after the working algorithm exposes a reason to optimize. This is not a correctness blocker or a mandatory representation change. |

## Retained graph view implementation checklist

The tasks below record the completed implementation batch. Host-boundary
scheduling, required operating observations and Eliot-facing documentation are
complete. Both physical layouts and the existing exclusive mode are covered by
the recorded runtime qualification. Larger-scale optimization remains optional
and should start from measurements rather than new speculative machinery.

1. Define the exact durable E cut using existing publication evidence. Trace the
   object/root commit and scan-recovery paths; specify which bodies, layouts and
   commit evidence must survive. Add format fields only for facts not already
   recoverable from committed records.
2. Implement historical lookup using a RAM index of immutable committed
   persistent sources, independent of process-local MVCC chains.
   `PagedRuntimeGraph` in `crates/wasmtime/src/runtime/transaction/state.rs`
   now validates its view argument and reads retained E sources directly. It does
   not refresh the live object table for historical reads. Full MVCC rebase can remain at quiescent
   boundaries only if it preserves this separate E index and its durable
   dependencies. No persisted object-address directory is introduced.
3. Recover E and the matching version index by scanning retained storage. Keep
   partial-array cursors tied to the selected version. Release view protections
   only after durable cycle replacement and independent reader protections
   permit it.
4. Verify a graph at E, commit changed fields/edges and an array afterward, and
   check that E reads remain unchanged while current reads see the new values.
   Check an abort, cold recovery, a resumed partial array and eventual release
   of old versions. Run the affected default/MVCC regressions sequentially.
5. Update the result ledger and this checklist. Preserve concrete state/record/
   type findings for later documentation, and record gaps from the root and
   publication audit as explicit prerequisites for stage 4.

Implementation tasks identified by the model/source review:

- [x] Capture E against a certified baseline C plus exact closed suffix
  positions for each scoped stream. Encode baseline-only and new-stream empty
  suffixes explicitly; the existing aggregate application counts are not a
  historical record-selection interface.
- [x] Expose complete committed E/current winner inventories before root or
  liveness filtering. Rebuild them by scanning C and accepted suffix records.
- [x] Derive post-E protection from missing/different committed record versions
  in those inventories, including old-ID promotion. Check monotonicity and
  prevent deletion/reuse until F; exclude the old version-bumping compactor
  during the active view.
- [x] Add a cycle retention fence for C/carry proof, E bodies, commit evidence,
  layout/undo dependencies and GC context/checkpoints. Existing body-span
  leases alone do not provide this protection and must not be allocated once
  per heap object as a substitute.
- [x] Bind partial scans to E record versions; reconstruct them after an
  accepted commit whose acknowledgement or RAM visibility was lost.
- [x] Before stage 4, gate new host mutator calls for maintenance, complete
  root/API coverage and install final F authority. The gate must not block
  nested transactions inside a guest frame that must first return to the host.
- [x] Make sealed F survivor/copy coverage sufficient for recovery after E
  bodies are released; an E-only completed mark does not authorize later
  application-state reclamation.
- [x] Reorder the current postmark pipeline: close admission and prepare/seal
  latest-F survivor authority before `WholeDead`, mixed-chunk reclamation or
  metadata forgetting. Seal the explicit Keep union in PGC before cleanup, reconcile all its latest-F
  records (including floating E-only descendants), and let later control-copy
  preparation enumerate the cleaned resident survivor table.
- [x] Replace the single pending-GC admission predicate with explicit phase
  permissions for user entry, exclusive maintenance, recovery and retirement.
  Update existing source-lease/capture guards consistently; opening user
  admission must not also grant physical-retirement permission.

Completion evidence is in the implementation report: actual old-version reads,
new writers after restart, final latest-value preservation, intermediate/final
crash exits, host aliases, promotion, and physical retirement admission tests.
The final exclusive stage still has synchronous metadata scans and whole-record
validation; no hard wall-clock or total-memory bound is claimed.

The remaining sections preserve the original implementation sequence and its
acceptance criteria. Completed status is recorded in the checklist above; the
current behavior is described in the Eliot document and completion report.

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
| 5. Schedule maintenance automatically | Implemented host-call/instance/poll scheduling, periodic triggers, optional pressure probes/hold and status | Ordinary sustained calls complete cycles and reuse storage; pre-entry backpressure is distinguishable from post-call maintenance failure. Watermarks are advisory: existing checked native allocation/refusal is authoritative, with no invented hard reserve. |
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

Implemented in `runtime/store/transaction_gc_schedule.rs` with typed/dynamic
function and pre-instance hooks. Counter/hold scheduling is process-local; GC
manifest authority remains durable. See the automatic-maintenance report for
behavior, models, workload costs and the public API. Thresholds remain
configuration/workload decisions.

- Trigger a cycle from allocation/storage pressure or an explicit request.
- Advance one active cycle with configurable work and durability batch budgets.
- Start maintenance early using a configurable periodic trigger and optional
  per-region whole-block watermark. Do not equate a sampled watermark with
  reserved capacity: bounded models expose burst, sampling-gap and fragmentation
  exhaustion. Retain native checked reservation/refusal and observable
  backpressure. Hold after an unmet watermark instead of repeatedly collecting
  unchanged geometry; probe age includes refused/poll attempts.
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
