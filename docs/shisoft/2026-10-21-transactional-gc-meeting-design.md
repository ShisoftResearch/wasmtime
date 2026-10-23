# Transactional garbage collector design after the October meetings

Date: 2026-10-21. Status: design proposal, not an implemented online collector.

Implementation update, 2026-10-23: the first quiescent implementation now has
bounded tracing slices, batched main-log progress, crash resumption, completed
liveness checkpoints, and whole-dead chunk retirement. Online collection,
bounded mixed-chunk cleaning, and GC-log truncation remain future work. See the
[implementation and validation report](2026-10-23-durable-gc-implementation.md)
for the public API, tested behavior, and remaining limits.

The proposed target is a coarse-grained incremental tracing collector whose
progress is committed in small maintenance transactions, followed by a bounded
block cleaner. Keep the existing quiescent collector as a reference and fallback.
Do not start by adopting LXR, adding reference counting, or trying to eliminate
all collector conflicts.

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

| Component | Present behavior | Gap relative to the proposed collector |
| --- | --- | --- |
| Native volatile collection | `Store::transaction_gc` traces registered roots and compacts RAM records at quiescent host boundaries | Does not collect with live guest frames or active/suspended transactions |
| Persistent tracing | `PersistentGcState` stores a reachable set and gray worklist and supports object-count budgets | State is volatile, follows current records, and is not a durable epoch snapshot |
| Commit integration | Root/edge deltas feed persistent marking; relevant commits can invalidate the cached marker | Not an automatically resumable concurrent trace; progress can restart |
| Completion | `finish_persistent_gc_cycle_and_sweep_uncoordinated` drains remaining marking work | Completion can do unbounded work despite earlier bounded steps |
| MVCC coordination | GC takes an exclusive barrier after all snapshots and pending commits finish, then rebases versions | An online cycle needs a different, nonexclusive snapshot-retention permit |
| Recovery | Mapped recovery rebuilds reachable objects using recovered roots and a trace | No completed-GC liveness checkpoint fast path |
| Persistent cleaning | Maintenance transactions copy records and publish stable-identity replacements | Reuse the publication mechanism; add online version validation, bounded selection, and reader-safe retirement |

Relevant code:

- `crates/wasmtime/src/runtime/store/gc.rs:1021`
- `crates/wasmtime/src/runtime/transaction/object_gc.rs:276`
- `crates/wasmtime/src/runtime/transaction/state.rs:4081`
- `crates/wasmtime/src/runtime/transaction/state.rs:4465`
- `crates/wasmtime/src/runtime/transaction/state.rs:4505`
- `crates/wasmtime/src/runtime/transaction/mvcc/coordinator.rs:100`
- `crates/wasmtime/src/runtime/transaction/object_table.rs:2573`
- `crates/wasmtime/src/runtime/transaction/state.rs:4581`

These observations come from source inspection, not a new runtime test run.

## Two kinds of reachability

Maintain separate answers to these questions:

1. **Must this object survive a process restart?** Follow committed persistent
   roots, including the roots supported by the store's persistence contract.
2. **Can current execution still use this object?** Also follow transactional
   globals, live locals/operands, host-owned roots, suspended execution, active
   transaction workspaces, and cross-heap bridges.

A local `x` assigned `Node(10)` inside a transaction remains a runtime root even
when no persistent root reaches it. Later attaching that same object to a
persistent root must preserve identity. Detaching it again does not make it
garbage while `x` remains live. A no-permission reference still keeps identity
alive: `NONE` is not a dead-reference marker.

Use one logical identity throughout. The current process-local handle to
backing `ObjectId` to record-location indirection can remain. Promotion may
change a backing identity while preserving its process-local handle; copying
records must not change the program's reference identity. Durable GC metadata
must use durable object identities and store generations, never process-local
handles or machine addresses.

For a first collector, retain a persistent record conservatively while runtime
pins still need it. Reclaiming that record earlier requires preserving/rebinding
the live runtime value to another valid backing representation. Do not simply
delete it because its last persistent root was cleared.

The durable incremental cycle is for the persistent graph. Keep volatile native
collection separate and quiescent initially; retaining a volatile root must not
cause persistence. Where a transient graph leads to persistent objects, retain
those durable targets without serializing the transient graph or its handles.
After a crash those transient roots disappear; conservative retention of their
durable targets until a later cycle is safe.

## The epoch and the unit of work

Use a collector-owned maintenance namespace, separate from user heap roots.
A recoverable cycle has the following logical state; this does not require a
separate persistent copy of each RAM structure:

- An epoch ID, phase, and monotonically increasing committed step number.
- A captured root manifest and a consistent heap view at epoch `E`.
- A protected allocation frontier and a committed-publication frontier.
- Mark state, gray work, and scan cursors for partially scanned arrays/objects.
- Candidate block generations and a retirement cursor.
- A checkpoint reference plus the main-log cuts needed for GC replay.

Cleaning candidates and their scheduling order can be reconstructed. Persist
the authoritative publication, retirement, and generation information needed
for safe recovery, rather than a second durable copy of the candidate index.

The phase sequence is `Idle -> Marking -> MarkComplete -> Evacuating -> Idle`.
Each durable progress batch is a small transaction against this metadata, not
one large application transaction covering the whole cycle. Several bounded
execution slices may contribute to one batch. Persist the source/version view
necessary to resume it as well as the worklist.

A marking increment reads a bounded amount of gray work, scans edges in the
epoch view, and atomically commits newly marked identities, worklist additions,
completed removals, and partial-scan positions. Publishing a mark without its
required work item can permanently lose traversal work. Publishing a work
removal before scanning/queuing its children has the same problem.

Keep mark changes in RAM and append compact progress deltas through the durable
transaction protocol. Periodically write a checkpoint. This avoids requiring
one random persistent write for every newly marked object. Replay is idempotent
by epoch and step number; an uncommitted step has no visible progress.

Budget **edges or bytes**, not only objects. A single large array can otherwise
make an ostensibly one-object step arbitrarily expensive. Mark an object fully
scanned only after its last outgoing edge is processed. A finish request must
report remaining work instead of silently draining the entire heap.

## Sequential persistence with a small write footprint

Design refinement, October 23: batch durable changes into sequential append
streams and reconstruct derived state in RAM. Measure both appended bytes and
flushes. A logical append API alone does not establish sequential physical I/O;
segment allocation, commit publication, and backend metadata must be audited.
The existing durable backend exposes `mark_last_log_entry_committed`, so reuse
of its protocol does not yet imply that every write is an append. An append-only
commit trailer is a possible format change, requiring its own crash tests.

GC records share the main durable transaction log. The collector-owned namespace
means distinct record types within that log, not a separate GC journal, file, or
independently committed durability path. Application transactions and bounded GC
maintenance transactions use the same append, validation, commit, and recovery
machinery. GC increments retain their own transaction boundaries; sharing the log
does not require attaching them to an application transaction or sharing its fate.

For example, the shared log can contain committed application updates, a committed
`MarkStep`, more application updates, then a `CheckpointPublish`. Reuse application
publications directly instead of mirroring them into GC records. A physical append
position alone does not establish commit order across transaction streams: replay
cuts must identify a consistent committed frontier using the existing protocol,
with per-stream positions where needed. GC must not skip an earlier appended
transaction that commits after the frontier was captured.

Checkpoint chunks use the existing append-only data-record storage, with their
manifest publication committed in the main log. This preserves the backend's
existing separation of data payloads and transaction records without introducing
a GC-specific persistence system. Write large checkpoints in bounded chunks so
they do not monopolize the shared append path. Sharing the log permits future
flush batching, but does not by itself implement group commit.

Keep GC metadata outside the user-object reachability graph. Its storage is
retained by committed checkpoint/log dependencies and reclaimed by segment
retirement, so collecting GC metadata does not recursively require another
object collector. For mixed segments, retirement must satisfy both application
and GC recovery requirements. Publishing a GC checkpoint alone cannot authorize
truncation of application history; an application checkpoint cannot discard GC
progress still needed for recovery either.

| Logical state | Authoritative durable representation | Reconstructed RAM state |
| --- | --- | --- |
| Object contents and versions | Existing committed application records | Loaded payloads and version lookup |
| Object locations | Existing committed publications and relocations | Object directory |
| Cycle identity and protected view | Cycle-start record and referenced root/version metadata | Epoch protection and root traversal |
| Discovery and scan progress | Batched discovery IDs, scan completions, and partial cursors | Mark set and pending-work scheduler |
| Completed collection | Published liveness checkpoint with coverage and replay cut | Eligibility for logical reclamation |
| Physical storage reuse | Committed retirement/allocation records with generations | Free-space and occupancy indexes |
| Cleaning priority and statistics | No separate required records | Recomputed candidates, counters, and priorities |

The proposed logical record vocabulary is:

```text
CycleStart(epoch, protected_view, root_manifest_ref, birth_frontier, replay_cut)
MarkStep(epoch, step, discovered_ids, completed_ids, cursor_updates, publication_cut)
CheckpointPublish(epoch, covered_step, covered_publication_cut, manifest_ref)
MarkComplete(epoch, completed_checkpoint_ref, coverage, publication_cut)
CycleEnd(epoch)
```

These are proposed logical contents, not an assigned binary encoding. Existing
transaction framing should supply record validation, ordering, and commit
visibility where possible. References use durable identities and generations.
Roots and version metadata already durably available may be referenced, provided
their retention is established before collection depends on them. Any extra
runtime-derived durable targets that cannot be reconstructed need explicit
conservative seed records; volatile objects themselves remain volatile.

Each committed discovery makes an object both marked and pending. A committed
scan completion removes it from pending work. Pending work is therefore the
discovered set minus completed scans, augmented by partial-scan positions; a
second durable queue is unnecessary. Its RAM order can change after recovery.
Scan completion and child discoveries must belong to the same atomic batch.
A cursor names the exact retained source view/version and next edge position.
Malformed roots or edges prevent publication of a successful completion.

For the first implementation, record discovered IDs once per cycle and encode
them compactly within a batch. Record a completion once per object and coalesce
multiple cursor advances within a batch. Reuse existing application records for
allocations, promotions, and relocations; persist the consumed publication cut
atomically with the progress they cause. If required root/publication changes
are absent from that log, add the missing information to their commit protocol.
Do not assume existing records contain every online barrier event.

GC logging is batched and resumable from the first implementation. Separate the
execution-slice budget from the durable-batch budget: several small slices may
accumulate progress in RAM before one atomic append/commit in the main log.
`MarkStep` denotes that durable batch; its step number advances only at commit.
Deduplicate discoveries and coalesce cursor advances across the buffered slices,
while retaining every child discovery required by any recorded scan completion.

Close a batch before exceeding its encoded-byte limit or its cumulative scanned
work limit, including work that discovers no new objects. A maximum buffered age
is an additional flush trigger checked by the maintenance scheduler, not a hard
real-time guarantee. Flush on an explicit durable-progress request or before a
phase transition that depends on the buffered work. Yielding a CPU slice alone
does not require a commit. A checkpoint covers committed progress only. Budget
checks must split large scans before they exceed a limit; one large object must
not become an exception to the bound.

Maintain a working frontier and a last-committed frontier. Report buffered work
separately from durable progress. On restart, load the committed checkpoint and
replay complete batches in epoch/step order, then reconstruct pending scans and
their cursors. An incomplete batch has no visible effect: only the bounded work
since the last committed frontier is repeated, in addition to checkpoint/log
replay. Retain all source versions and publication history needed to repeat it.
Replay is idempotent, and the protocol validates batch continuity and integrity
before using progress for reclamation. A torn tail is not permission to ignore
corruption in an earlier committed batch.

Initially allow only one GC progress batch in flight per collection. If commit
fails or its outcome is uncertain, stop advancing the working frontier until
the durable outcome is resolved or state is rebuilt from committed progress.
No reclamation decision may depend on progress that exists only in RAM.
Batching GC deltas is required; sharing a flush with application transactions is
a separate group-commit optimization and is not assumed by this protocol.

Discovery IDs are themselves derivable by rescanning retained object versions.
Omitting them could reduce writes further, but moves graph reads and traversal
work into recovery. Keep explicit discoveries initially to make replay simple
and measurable; choose that trade-off using measured write volume and recovery
work rather than attempting to minimize metadata independently of recovery.

## Checkpoints, recovery, and space bounds

A checkpoint contains compact discovered/completed sets, partial cursors, epoch
metadata, and the precise log cuts it covers. It need not also contain a queue,
object directory, cleaning-priority heap, or cached occupancy counts. Completed
liveness snapshots need no pending-work state. A later collector may store only
changed immutable checkpoint chunks and share unchanged chunks if full snapshot
write volume becomes significant; sharing requires tracking their retention.

Build a checkpoint over a fixed committed step using bounded sequential chunks.
Keep later deltas in the log while the checkpoint is built; do not scan a changing
RAM set without a consistent snapshot mechanism. Publish the manifest only after
all referenced chunks are durable. Manifest construction and root enumeration
also need cursors if they can exceed an increment's budget. Unpublished chunks
are discardable, and the previous checkpoint plus its log remains authoritative.

Trigger checkpoints by retained log bytes and estimated replay work. Checkpoint
frequency trades extra snapshot writes against recovery time and retained space.
Recovery is proportional to checkpoint loading plus the retained log tail, not
constant time. Record the chosen thresholds and enforce them with maintenance
scheduling or backpressure when the collector cannot keep up.

On recovery:

1. Find and validate a published checkpoint and its committed log tail. Restore
   generation/allocation metadata and all retention dependencies before enabling
   any cleaner or mutator that could discard required versions.
2. Rebuild the directory from authoritative object publications, applying the
   completed liveness checkpoint and subsequent allocation/promotion/publication
   history where available. A storage scan may still be required.
3. Replay each committed GC step once by epoch/step number. Ignore an incomplete
   tail; an older valid checkpoint is usable only if its required tail survives.
4. Reconstruct pending work and resume the phase. For the first implementation,
   finish or safely abandon the quiescent cycle before reopening application
   admission. An unavailable epoch view requires a new safe trace, not reuse of
   a partially reconstructed liveness result.

Retire a metadata segment only when no checkpoint, application recovery chain,
protected version, or reader still depends on it. Completed liveness information
must remain recoverable even after `CycleEnd`; otherwise dead records could
reappear in a later directory rebuild. Reserve destination and metadata space
for checkpointing and cleaning before admitting more writes. If the reserve is
insufficient, apply backpressure rather than reclaiming unproven garbage.

Bound scanned edges/bytes, encoded metadata, copied bytes, and checkpoint output
per increment. Device flush latency is outside a strict CPU/work budget. Large
records must support resumable copying or have an enforced size bound; copying
one arbitrary object is not a bounded operation. The first quiescent collector
can bound individual maintenance calls while keeping mutators stopped for the
whole cycle; bounded application pauses require the later online protocol.

## Why transactional increments are not sufficient

Consider two reachable objects `A` and `B`, with `A.next = X` and `B.next = null`.

1. GC scans `B` and finds no child.
2. One atomic application transaction moves `X` from `A.next` to `B.next`.
3. GC scans `A` and finds no child.

`X` was reachable before and after the application transaction, but a collector
that uses a fresh current snapshot for each increment misses it. Making every
increment transactional did not prevent the error.

For the MVCC implementation, the preferred online design fixes the cycle's
view at `E`. Every increment reads the graph as of `E`, even though it commits
its own progress later. Pin the root versions, object versions, and physical
records that view requires. Include GC epochs in the version-pruning horizon
alongside application snapshots. The existing exclusive GC barrier cannot
simply be relaxed: its full-rebase assumptions would no longer hold.

Retain objects born after `E` for this cycle. A publication/root-registration
hook must also account for runtime-to-persistent promotion, root handoff, and
objects referenced from newly published versions. Allocating a new object black
is not permission to ignore its references to older objects. Use the complete
initial runtime root cut and conservative shading of relevant publication/root
targets until a smaller barrier set is proved sufficient.

An empty RAM queue alone is not an online completion condition. Close marking
against a coordinated publication/root-registration cut, consume all required
events through that cut, and commit completion only after their tracing work
is complete. Subsequent publications must preserve protection through cleaning;
they cannot expose an unprotected old target while a cleaner retires it. The
first quiescent implementation avoids this race by keeping mutators stopped.
After durable marking completion, release the marking-view pin when its view
is no longer needed, while retaining cycle liveness protection and independent
reader/version pins. Otherwise the marking pin could prevent cleaning forever.

The non-MVCC profile cannot obtain historical visibility merely by using the
same API name. Keep its existing quiescent collector until there is a separately
verified old-edge logging or version-retention adapter. An incremental-update
barrier scheme is another possible design, but not the same proof as the fixed
snapshot design.

## Root tracing and stack scanning

Stable handles avoid rewriting every stack slot when a payload moves. They do
not tell the collector which handles are live.

The current native collector is safe by deferring when Wasm frames are live.
Keep that restriction in the first milestone. To collect during a long-running
guest call, introduce precise native-transactional root maps or a shadow-stack
equivalent at safepoints. Cover callers, locals, spilled operands/registers,
host callbacks, suspended continuations, pending exceptions, and transactional
workspaces. Coordinate the root cut across all Stores sharing the region.

Do not feed native handles to the ordinary moving WasmGC tracer as if they were
`VMGcRef` values. `FuncEnvironment::val_ty_needs_stack_map` currently excludes
native transactional references except the external-reference top type
(`crates/cranelift/src/func_environ.rs:1504`). Extending root discovery therefore
requires compiler/runtime work, not just turning on the existing stack walker.
Retain ordinary-GC wrapper ownership and audit both directions of cross-heap
references, including cycles.

Thus the answer to the earlier stack question is precise: **no stack-frame
rewriting for relocation; root tracing is needed for collection with live
frames, and is not implemented by the current quiescent collector.**

## Recovery without a mandatory new trace

Maintain two distinct durable products:

1. **In-progress cycle state:** enough epoch view, marks, queue, and cursors to
   resume the last committed increment after a crash.
2. **Completed liveness checkpoint:** a valid completed cycle's live identities,
   protected frontier, and replay position, used when rebuilding the object
   directory without tracing the whole graph again.

Persisting only the queue and bitmap is insufficient if recovery discarded the
historical graph they describe. Either preserve/rebuild the epoch's committed
version view, or abandon that incomplete cycle and start a new safe trace. The
latter is a fallback, not crash-resumable tracing.

Publish completed checkpoints through the normal durable commit protocol.
Rebuild the directory using the last complete checkpoint plus committed
allocations, promotions, root changes, and publications after its replay cut.
A completed bitmap alone is stale as soon as new objects are introduced. A
record's publication version is not a substitute for an object's birth sequence:
copying or updating an old object creates a new record, not a new identity.

Keep the existing root-tracing recovery path for a legacy store or an unavailable
valid checkpoint. Scanning storage to rebuild an index may still be necessary;
the target is to avoid a mandatory *new graph trace* at every ordinary restart,
not a promise of constant-time recovery. Initially avoid reusing durable object
identities; any later reuse needs generation-aware queues, checkpoints, and
references to prevent resurrection of a different object.

## Block evacuation and retirement

Start with sealed blocks and a simple occupancy threshold. For each bounded
copy increment:

1. Select the exact live/protected record and its expected object version,
   directory location, and source block generation.
2. Copy bytes to append-only destination storage without changing identity.
3. Validate that the source is still the version/location being relocated.
4. Commit the copy and conditional directory update with the existing durable
   publication protocol. If validation loses to a user update, retry or discard
   the copy; never overwrite the newer user version.
5. Retire a source block only after all required replacement publications are
   durable and no application snapshot, GC epoch, live runtime root, or reader
   pin requires one of its records. Advance its generation before reuse.

Do not use the mark bit for an object as the sole evidence that an entire block
is reclaimable: an older version in that block may still serve an old snapshot.
Preserve the copied value's logical MVCC commit timestamp. A higher physical
publication/relocation record number must not make unchanged contents appear
to be a newly committed application value.
Allow conservative conflicts/retries initially. Avoiding conflicts for
representation-only moves is an optimization after correctness is established.

## Implementation order and acceptance tests

1. **Durable marking state:** add replayable epochs, mark/worklist deltas, and
   byte/edge budgets. Initially stop mutators for the cycle and resume recovery
   before reopening application admission. Test every queue/mark crash boundary
   on fixed graphs, cycles, aliases, and arrays split across increments. Cover
   several slices per batch, byte/work/age triggers, coalesced cursors, partial
   writes, uncertain commit outcomes, and duplicate replay. Verify that recovery
   preserves committed batches and repeats only bounded uncommitted scan work.
2. **Completed checkpoint recovery:** distinguish in-progress and completed
   state; replay later allocations/promotions. Verify that dead old records are
   not resurrected and later live objects are not filtered by an old bitmap.
3. **Online MVCC marking:** add nonexclusive epoch pins, commit/root hooks,
   durable historical-view retention, and a complete supported root cut. Test
   pointer transfer between already-scanned and unscanned objects, aborts,
   `NONE` aliases, volatile-to-persistent promotion, and old reader snapshots.
4. **Bounded cleaning:** reuse existing maintenance publications, add conditional
   relocation and reader-safe retirement. Crash before/after each publication
   and retirement point, race copies against user updates, then reuse a block
   with a new generation and verify old references cannot revive.

Model the protocol on a tiny heap with exhaustive operation/crash interleavings
before tuning performance. Retain the quiescent collector as an oracle for final
reachability when all mutators are stopped. Measure maximum work per increment,
epoch duration, retained version bytes, metadata write volume, copy/reclaim
ratio, retries, and recovery work. Compare correctness and bounded progress,
not only throughput.

The first implementation task should be the epoch/progress model and its crash
tests, not a new allocator or wholesale replacement of WasmGC. This isolates
the new research obligation while preserving the working runtime baseline.

