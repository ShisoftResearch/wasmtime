# Transactional garbage collector design after the October meetings

Date: 2026-10-21. Revised: 2026-10-23 after implementation and storage research.
Status: proposal for scalable persistent GC; the first quiescent implementation
exists, but does not provide the end-to-end bounds described here.

Keep the global tracing algorithm. Store its progress in paged, compact metadata,
batch changes into the main log, checkpoint only changed pages, and reclaim
storage through a bounded cleaner. Borrow deferred updates and storage-local
work from PMOS without adopting its full train algorithm. Keep the quiescent
collector as a correctness reference; online barriers and MVCC protection come
after scalable metadata, recovery, and retirement. LXR and reference counting
remain outside this proposal.

The transcript index and raw ASR files are in `reports/meeting-transcripts/`.
Timestamps below are relative to the recordings. Meeting proposals and the
additional correctness requirements below are distinct: the discussion sketches
an algorithm, but does not establish its invariants.

## What the meetings establish

**October 7, 10:20–14:28:** persistence follows reachability, not the annotation
or storage domain of every alias. A `tglobal` and a `pglobal` can point to the
same object. Moving storage must not invalidate aliases. Eliot explicitly
discusses moving an object's storage and updating its object-table entry instead
of fixing every reference.

**October 7, 34:43–49:15:** selecting the highest committed version while scanning
the heap does not tell recovery which logical objects a completed GC found dead.
The discussion proposes persisting a completed liveness bitmap and accounting
for allocations/changes since that checkpoint. Reconstructing an index by a
storage scan and doing a new reachability trace are different operations; the
latter should not be mandatory at every ordinary restart.

**October 7, 51:50–1:04:43:** the incremental state is a mark set plus a gray
worklist. A maintenance transaction removes work, discovers children, adds new
marks/work, and reliably logs those changes together. Periodic checkpoints
bound replay. New allocations and competing application transactions need an
explicit protocol, including a progress policy when GC retries.

**October 14, 43:45–54:37:** GC increments need a tunable work budget. Eliot
explores snapshot-at-the-beginning reasoning: keep objects reachable at the
cycle's start and retain new allocations until a later cycle. His suggestion
that transaction versions could simplify barriers needs a concrete snapshot
retention and publication protocol.

**October 14, 54:38–57:25:** marking and physical reclamation are different
phases. Copy live contents out of sparse blocks in maintenance transactions,
publish new object-table locations, then reclaim whole blocks. Copying must
coordinate with application updates to avoid installing a stale version.

Eliot offers offline or stop-the-world tracing as an acceptable fallback, not
as a requirement to abandon incrementality. He explicitly leaves sophisticated
algorithms such as LXR outside the proposed basic collector. The broader thesis
goal remains a persistent transactional VM with replaceable concurrency,
recovery, and storage components, not a claim to the fastest GC.

October 8 also stresses that reopening a store must rebind types, modules, and
functions consistently. GC must preserve the metadata needed to interpret every
retained object. General code/schema evolution remains a separate problem.

## Where the implementation stands

The [directory checkpoint report](2026-10-24-directory-checkpoint-validation.md)
records the current increment and its validation. The
[paged implementation report](2026-10-23-paged-gc-validation.md) records the
preceding TLA+ gate, quiescent path, validation, and remaining limits. The
[earlier report](2026-10-23-durable-gc-implementation.md) describes the historical
DGC1 implementation. Passing tests do not establish end-to-end resource bounds
or terabyte-scale performance.

| Component | Current implementation | Remaining target |
| --- | --- | --- |
| Admission | `Store::transaction_persistent_gc` requires checked storage, one attached Store, and no guest frames or transaction; mutation stays blocked throughout a pending cycle | Keep this contract through the first scalable milestones |
| Roots | Paged positional root/frontier trees, sliced capture, and per-slot bridge visit state; no 64 KiB root-set cap | Bound initial Store handle enumeration and source-frontier construction |
| Tracing | Sparse paged marks/cursors/pending summaries, bounded dirty metadata and scan work | Further compression and measured end-to-end resource accounting |
| Logging | Main-log manifest batches, exact committed application cuts, and covered relocation-history retirement | Application nonobject-log retirement and lower checkpoint write volume |
| Checkpoints | Mark tree shares unchanged pages; current object directory is built in bounded phases and published before physical reclamation | Share unchanged directory pages, optimize mark path writes, and clean mixed metadata segments |
| Recovery | Latest directory base plus application/relocation tails; external final object index on the checkpoint path; completed-liveness filtering | Lazy loaded slots, bounded remaining legacy/nonobject state, and end-to-end recovery accounting |
| Reclamation | Cursor cleanup, whole-dead retirement, exact metadata retention, same-version mixed-chunk evacuation, and covered copy/decision retirement | Giant records, reclaiming copies despite newer tails, arbitrary metadata cleaning, and reserve management |
| MVCC | Exclusive barrier and rebase; no transactions between GC slices | Later nonexclusive snapshot pins and publication/root barriers |

Primary implementation locations are `runtime/store/gc.rs`,
`runtime/transaction/{durable_gc,state,object_table,region_runtime}.rs`, and
`runtime/vm/memory/tmemory/{durable_log,recovery,block_region}.rs`, all under
`crates/wasmtime/src/`. Existing volatile `Store::transaction_gc` remains separate.
Current slice bounds cover the new preparation/tracing/publication/cleanup
steps, but exclude initial recovery, Store root enumeration, and MVCC rebase.
Total runtime RAM and long-run retained disk space remain unbounded by this
implementation. The mixed cleaner limits encoded records to 64 KiB, source
chunks to 16 blocks, and its controller to source region zero. Newer relocation
tails conservatively defer copy retirement. Directory snapshots still rewrite
all live entries, and application nonobject logs remain retained. There is
no terabyte-scale benchmark evidence.

## Two kinds of reachability and stable identity

Maintain separate answers to these questions:

1. **Must this object survive a process restart?** Follow committed persistent
   roots, including the roots supported by the store's persistence contract.
2. **Can current execution still use this object?** Also follow transactional
   globals, live locals/operands, host-owned roots, suspended execution, active
   transaction workspaces, and cross-heap bridges.

A local `x` assigned `Node(10)` inside a transaction remains a runtime root even
when no persistent root reaches it. Later attaching it to a persistent root must
preserve identity. Detaching it does not make it garbage while `x` remains live.
A no-permission reference keeps identity alive: `NONE` is not a dead marker.

Keep logical identity stable through record movement. The process-local handle
to backing `ObjectId` to record-location indirection can remain. Promotion may
change backing identity while preserving the handle; relocation changes location,
not program identity. Durable metadata uses durable identities and store/block
generations, never process-local handles or machine addresses. Preserve the
allocation high-water mark; initially do not reuse durable object identities.

Retain persistent records conservatively while runtime pins need them. Earlier
reclamation requires preserving/rebinding the runtime value to valid backing.
Follow volatile graphs to durable targets without persisting the volatile graph.
After a crash those runtime roots disappear; retaining their durable targets
until a later cycle is safe. Paginating this traversal also requires bounded
visited-state storage, not merely a paged output manifest.

## Epoch state and paged metadata

The phase sequence is `Idle -> Marking -> MarkComplete -> Evacuating -> Idle`.
Logical cycle state consists of epoch/phase/committed step, a protected view,
paged roots, allocation frontier, consumed application positions, mark/scan
state, cursors, checkpoint references, and retirement progress. Avoid persisting
duplicate RAM structures that can be derived from these authoritative records.

Partition mark state by durable identity range. Use adaptive sparse arrays,
bitmaps, or runs so sparse high IDs do not allocate a bitmap up to the highest
historical ID. Discovered and scanned state determine pending work. Store scan
cursors only for unfinished scans, binding each cursor to its retained source
version/layout and next slot. One huge array must be scanned and copied in
pieces, or face an explicit enforced size limit.

Use a bounded metadata cache with budgets for dirty pages, buffered deltas, and
index pages. The durable pending directory contains hierarchical nonempty-page
summaries derived from mark state; recovery and scheduling must find the next
pending page without loading the whole directory or linearly searching all pages.
Cursor tables, root manifests, root-traversal visited state, and the page index
are paged too. No full live-ID set or extra full `BTreeSet` may be required for
reclamation. Recovery's winner index needs bounded external construction or a
persistent paged index; bounding the mark cache alone is insufficient.

GC metadata belongs to a maintenance namespace outside user reachability. Its
page/index references and log dependencies establish retention. Do not introduce
a recursive user-object collector to collect the collector's metadata.

An absent mark page is **unknown**, unless the published manifest and coverage
rules prove that range is empty. Failed reads, missing pages, and incomplete
index paths must never become implicit evidence that objects are garbage.

## Main-log batching and application-derived information

GC payloads use the existing data-record storage and main transaction log.
Distinct record types do not imply a separate journal or durability path.
Maintenance batches have their own transaction boundaries. The target is
sequential appends for metadata pages, deltas, and publication records; audit
allocation, commit markers, retirement, filesystem, and device behavior before
claiming every physical write is sequential. The existing backend still has
other write paths. Shared logging also does not itself implement group commit.

Several bounded scan slices contribute to one batch. Coalesce discoveries,
cursor advances, and page changes. Commit each scan advance/completion together
with **all discoveries it requires**, affected pending summaries, and consumed
application positions. Publishing completion without its children loses work.
For a scan with more discoveries than fit, stop before advancing past the
unpublished part. Publication across several payload chunks needs one durable
manifest/commit decision; incomplete chunks remain invisible.

Close a batch before encoded-byte, cumulative work, or buffered-RAM limits.
Count scans that discover nothing. Flush on explicit requests and dependent
phase transitions. A scheduler may add a maximum buffered-age trigger; the
current synchronous runtime has no wall-clock batching guarantee. CPU yielding
alone does not require a flush. Keep one batch in flight initially, distinguish
working from committed progress, and resolve uncertain commits by replay before
advancing. Repeated recovery applies batches idempotently by epoch/step.

Reuse application information where it is sufficient. Do not separately log
allocations, after-images, or relocations already available durably. However,
the current application log is a recovery substrate, not a complete GC delta
feed:

- Object publications contain after-images and layout IDs, not explicit old/new
  edge pairs. Removed edges require retained predecessor images/layouts or
  additional adjacency/barrier information. Inspect history before recovery
  reduces publications to latest-version winners.
- Consume only whole committed transactions. Provisional publications from
  aborted or incomplete transactions must not become authoritative GC events.
- Host aliases, runtime root handoffs, and volatile-to-durable graph changes are
  not all logged. Keep root capture/pins, and later add explicit root barriers.
- Historical versions needed by MVCC readers or the GC view remain protected;
  latest-version reachability alone cannot justify freeing their records.

Use per-stream consumed/checkpoint positions naming storage incarnation,
segment/chunk generation, and committed record boundaries. Commit counts are
change detectors, not replay addresses. Neither counts nor raw append offsets
prove a consistent cross-stream cut: define dependency/commit-order rules, and
account for transactions appended before a cut but committed later.

Persist consumed positions atomically with the GC effects they authorize.
Retain source log records, object images, predecessors when required, and type
layouts until replacement GC information is durable and replayable. Retention
positions cannot advance past an unmaterialized dependency. Explicit discoveries
remain the initial choice for tracing-generated information: deriving them by
rescanning is possible, but trades fewer writes for recovery reads and work.

## Incremental checkpoint publication

A checkpoint references immutable mark/progress pages, pending summaries,
cursors, roots, paged indexes, protected-view metadata, and replay positions.
Completed liveness needs no pending scans, but still needs coverage and identity
frontiers. It need not duplicate object contents, the object directory, a queue,
or cleaning priorities.

Checkpoint **only changed pages and index paths**, sharing unchanged pages with
earlier checkpoints. Do not rewrite the full discovered/live set every 64 batches.
Build over a fixed committed step, retaining later deltas until covered. Bound
page-chain depth and replay length through incremental consolidation of hot
pages. A page lookup or consolidation may not require replaying unbounded history.

Write page images/deltas and changed index nodes in bounded append chunks, then
publish a small durable manifest root with epoch, phase, covered step, replay
positions, coverage, and protected dependencies. The root references a paged
manifest; it must not grow into a list of every page in the heap. Stream-position,
coverage, and dependency lists must also be paged if they can exceed a batch.
Publish only after its complete dependency closure is durable. Reuse unchanged subtrees
without loading the full index. Keep old state authoritative until publication.

Proposed logical records, not an assigned binary encoding:

```text
CycleStart(epoch, view_ref, paged_roots_ref, birth_frontier, replay_positions)
ProgressBatch(epoch, step, page_changes, cursor_changes, consumed_positions)
CheckpointPublish(epoch, covered_step, manifest_root, replay_positions)
MarkComplete(epoch, completed_checkpoint_ref, coverage, publication_cut)
RelocationPublish(expected_source, replacement_ref, logical_version)
RetirementPublish(segment_generation, replacement_dependencies)
CycleEnd(epoch)
```

Existing framing supplies integrity and commit visibility where possible. Choose
checkpoint/consolidation frequency by retained bytes, dirty-page pressure, and
estimated replay work, rather than a fixed batch count. Enforce thresholds by
maintenance scheduling or backpressure. This bounds configured replay tails,
not total recovery time independently of heap size or device latency.

## Crash recovery and reclamation evidence

Recovery first validates a published manifest and its dependencies, restores
generation/allocation state and retention protections, then replays committed
batches after its per-stream positions. Load metadata pages on demand; rebuild
pending summaries incrementally if necessary. Index reconstruction, replay,
root loading, and eligibility traversal need resumable cursors and RAM/I/O
budgets. Corruption in a committed prefix is an error, not a disposable torn tail.

| Durable state at crash | Safe action |
| --- | --- |
| Scanning occurred only in RAM | Repeat uncommitted work from the last committed frontier; retain source records |
| Progress committed, completed liveness not published | Resume scanning/checkpointing; absence from partial marks proves nothing |
| Complete liveness checkpoint committed, cleanup unfinished | Preserve its live/protected objects; resume safe cleanup or defer it conservatively |
| Copies durable, replacement mapping not published | Use the old mapping; unpublished copies are reclaimable when dependencies permit |
| Replacement published, old segment not retired | Use the replacement; keep the old segment until all pins/dependencies clear |

Only a complete, validated liveness proof for the protected view authorizes
logical reclamation. Actual deletion must not precede durable evidence and then
wait for a later batched log. Uncommitted scanning can be repeated; unlogged
destruction cannot be repaired that way. Retain completed liveness evidence after
`CycleEnd` so index rebuilding cannot resurrect dead historical records.

Completed liveness plus later committed allocations/promotions/publications can
support directory rebuilding without a new graph trace only after that delta
protocol is proved. New physical record versions are not new object births.
The present implementation uses its completed checkpoint only when application
frontiers are unchanged; otherwise it safely retraces. Keep that and legacy-store
fallbacks. Missing epoch source history requires a new safe trace, not treating
partial progress as complete. That fallback requires an intact authoritative
application graph; missing committed data is corruption, not grounds to discard
liveness evidence. Initial recovery keeps mutators excluded.

## Bounded cleaning, log retirement, and storage lifecycle

For each bounded increment on a sealed mixed chunk:

1. Select live/protected records and current metadata using paged eligibility
   lookups, recording expected versions, source locations, and generations.
2. Copy bounded ranges into append storage without changing object identity.
   Giant records need partial-copy state; incomplete copies are not published.
3. Persist copies and validate the expected source before committing conditional
   replacement locations. A lost validation must not overwrite a newer value.
4. Preserve logical MVCC timestamps: physical relocation is not a user update.
5. Retire the source only after durable replacements and after application
   readers, GC views, runtime pins, and recovery consumers release it.

Retirement applies to application and GC metadata together. A shared segment
cannot be deleted while any surviving checkpoint page/index, replay tail,
source image, layout, root publication, version, or reader needs it. Check the
transitive dependency closure, including shared unchanged checkpoint pages.
Do not infer dispensability from a GC checkpoint alone or from an application
checkpoint alone. Segment metadata needs a resumable retention index; do not
recompute the entire dependency graph on every retirement attempt.

Use an explicit lifecycle: writable, sealed, selected/copying, replacements
published, waiting for pins, retired, reusable under a new generation. Commit
authoritative retirement/allocation state before reuse; stale log addresses
must not match a new incarnation. Unpublished copies/checkpoints can be cleaned
only once they are known not to belong to an unresolved commit.

Keep approximate occupancy, garbage counters, and cleaning scores volatile and
reconstruct them incrementally. Losing them changes scheduling, not correctness.
Exact eligibility comes from committed records, liveness, and retention state.
Reserve destination space for copying, metadata consolidation, checkpoint
publication, and their log framing before admitting writes. Apply backpressure
when reserves or replay limits are threatened; never free unproven garbage to
break a space shortage. Conservative retention is safe, but eventual reclamation
requires an explicit maintenance/progress policy.

## Later online protocol and root tracing

Transactional increments alone do not establish a consistent trace. If GC scans
`B`, an application transaction moves `X` from `A.next` to `B.next`, and GC then
scans `A`, tracing fresh current versions can miss `X` although it stays reachable.

The preferred MVCC extension fixes view `E`, pins its roots/versions/records,
and adds GC epochs to pruning horizons. Retain new allocations conservatively
for the cycle. Publication and root hooks must protect older targets referenced
by new objects, promotions, and root handoffs; allocating a new object black
does not make its children safe. Aborted/provisional graphs require separate
protection while usable. The existing exclusive barrier/rebase cannot simply be
relaxed. Non-MVCC needs its own proved old-edge or version-retention adapter.

Online completion closes against a consistent publication/root-registration cut,
consumes required events, and finishes their scanning before committing complete
liveness. Later publications must preserve protection through cleaning. Release
the marking-view pin when no longer needed while retaining independent reader
and liveness protection, or cleaning may remain blocked forever.

Stable handles avoid stack-frame rewriting for relocation; they do not discover
live roots. Current collection defers with live guest frames. Online guest
collection needs precise root maps or a shadow stack covering callers, locals,
operands/register spills, host callbacks, continuations, exceptions, workspaces,
and Stores sharing the runtime. Native transactional references cannot simply
be passed as `VMGcRef` to the moving WasmGC tracer. Audit both directions of
ordinary-GC bridges and cycles. Root pagination must preserve a consistent root
cut or use barriers; splitting enumeration across calls alone is insufficient.

## Budgets, milestones, and acceptance tests

Budget scanned edges/bytes, metadata/cache RAM, dirty output, index traversal,
root/bridge capture, recovery replay and winner construction, checkpoint output,
copy bytes, retirement/dependency work, and log consolidation. APIs report pending
work instead of draining an entire phase at finish. Include rereads and temporary
sets in accounting. Device flush latency is outside a strict CPU/work bound.
Quiescent bounded calls still leave transactions paused for the whole cycle;
bounded application pauses require the later online protocol.

1. **Scalable quiescent metadata/checkpoint/recovery and retirement:** replace
   full maps, root manifests, and full-set checkpoint rewrites with paged state;
   establish replay positions and dependency-safe GC-history retirement. Finish
   recovery before mutation admission. Keep existing whole-dead retirement.
2. **Bounded mixed-chunk cleaner:** range copying, conditional publication,
   generation-safe reuse, reader/pin checks, reserve management, and resumable
   metadata/application segment cleaning. Reuse the same publication machinery.
3. **Online barriers and MVCC:** nonexclusive epoch protection, consistent cuts,
   root/publication hooks, and historical-view retention. Retain quiescent mode
   as fallback and oracle.

Future acceptance tests, distinct from the report's already-passed suites:

- Exhaustive tiny-graph operation/crash interleavings, aliases, cycles, `NONE`
  references, root handoffs, promotions, and aborts; compare with quiescent tracing.
- Fault injection before/after every page, batch, manifest, relocation, retirement,
  and generation publication; uncertain commits, duplicates, corruption, and
  repeated crashes. Cursor/completion cannot commit without required discoveries.
- Missing mark page versus explicitly empty range; shared checkpoint dependency
  closure; source log/image/layout retirement blocked until replacement is durable;
  recovery after older history has actually been removed.
- Sparse high IDs and synthetic billion-ID address ranges under a small cache,
  paged roots and pending lookup, giant arrays/records, bounded consolidation,
  recovery winner construction, and cleanup without extra full live sets. These
  are scalability tests, not evidence of a terabyte deployment or benchmark.
- Fill storage near reserve limits, stalled readers, retries, interrupted cleaning,
  concurrent updates in the later online phase, and stale-generation replay.
- Measure peak RAM including transient allocations; bytes read/written, rereads,
  flushes, maximum work per call, checkpoint/path amplification, replay work,
  retained history/version bytes, copy/reclaim ratio, and recovery latency.

## Research basis and remaining format decisions

[Maheshwari and Liskov, partitioned large-object-store GC](https://sigmodrecord.org/publications/sigmodRecord/9706/pdfs/253262.253338.pdf),
especially §§3.4 and 4.7, motivates disk-resident marks and batching. It proposes
deriving reference information from retained application logs and materializing
dependent GC information before source truncation. Its evaluated prototype did
not implement crash recovery or truncation; those are not experimental evidence
for our protocol.

[Original PMOS](https://scispace.com/pdf/pmos-a-complete-and-coarse-grained-incremental-garbage-4ulfzue90z.pdf)
and the [later implementation paper](https://archive.cs.st-andrews.ac.uk/papers/download/MBM%2B99.pdf)
motivate regional work and deferred reference/relocation updates using underlying
persistence mechanisms. This proposal borrows those ideas while keeping global
tracing; it does not implement PMOS trains or their remembered-reference proof.

[WiscKey](https://research.cs.wisc.edu/wind/Publications/wisckey-fast16.pdf),
§3.3.2, motivates copy, persist, publish mappings/cleaning position, then reclaim.
Its key-value validity test does not solve arbitrary graph reachability.
[Sprite LFS](https://www.cs.cmu.edu/~15712/papers/rosenblum92.pdf), §4, motivates
checkpoint publication over appended data/metadata. Changed-page indexes and
our dependency rules are design adaptations, not claims that these systems
already implement our collector.

[Pacman](https://www.usenix.org/system/files/atc22-wang-jing.pdf), §§3.2–3.5,
motivates reconstructible volatile cleaning metadata and batching; its key-value
reconstruction does not replace persistent graph-tracing progress.
[Roaring's format](https://github.com/RoaringBitmap/RoaringFormatSpec) supplies
adaptive array/bitmap/run representations, not paging or crash consistency.

Before coding the next format, choose page/container sizes, cache and delta-chain
limits, the paged-index/pending-summary layout, manifest discovery and fallback,
cross-stream cut/retention rules, and source-history requirements. Specify durable
segment lifecycle records, reserve thresholds, and the treatment of later commits
after completed liveness. These choices need protocol models and measured I/O;
the safety requirements above are fixed even while the binary format is open.
