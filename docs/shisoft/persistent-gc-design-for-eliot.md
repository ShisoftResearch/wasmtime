# Persistent GC: the graph we trace, the values we keep, and the history we replace

Later implementation update: [interleaved marking without application MVCC](2026-11-09-single-version-gc-interleaving-results.md)
is qualified in `cf668e7b8d`. Both visibility modes can use the retained-E
algorithm. The pinned source/evidence description below records the earlier
MVCC-qualified window; its MVCC-only availability statements are superseded by
that update. Capture, closing and reclamation remain exclusive.

Review document for Eliot, November 9, 2026. This is the complete algorithm,
implementation and evidence-scope description for the GC interleaving worktree
at local source commit `ca66da6b46`, including the iterative transactional
promotion fix `b853d38bb9` described below. The GC protocol itself is unchanged
from the measurement baseline `d82fb88066`.
The [completion results](2026-11-09-gc-autopilot-completion-results.md) collect
release qualification, measured results and source bindings. Earlier dated
reports remain separate historical evidence with their original settings.

## The algorithm in plain language

At a quiet host boundary, save the roots and a precise description of which
committed object versions exist. Call this starting graph **E**. Walk that same
graph over several maintenance calls. Application transactions may run between
marking calls in the supported MVCC mode, but their writes do not change what
this walk reads. A saved array cursor always continues through its E version.

When the walk finishes, stop application admission. Call the current committed
state **F**. Keep every object found by the E walk, plus every object whose
current committed version is new or different since E. For each kept identity,
keep its **latest F contents**. Thus the old graph decides a conservative set of
identities; it does not restore old application values.

Finally, copy records as needed and publish a complete recovery replacement,
**C**. Only after this authority is durable and its dependencies have been
checked may covered old log storage be retired and reused. Finishing marking,
finishing a copy, and replacing recovery history are three different events.

The cost of this simple rule is floating garbage: an object reachable at E, or
published after E and subsequently dropped, can survive this cycle. A later
cycle can reclaim it. The benefit is that marking has a fixed, finite graph;
it does not chase an indefinitely growing stream of application updates.

```mermaid
flowchart LR
  A[Exclusive: capture E roots and exact cut] --> B[Trace fixed E graph]
  B --> D[Application transactions]
  D --> B
  B --> F[Exclusive: seal latest-value union at F]
  F --> C[Publish checked replacement C]
  C --> R[Retire covered unprotected storage]
```

The loop applies only while marking remains open. Capture, recovery, F closing,
copying and physical cleanup exclude application transactions. Sliced calls can
return while admission stays closed; the report's `transactions_allowed` flag
is the permission to run application work. A slice budget is a work budget,
not a maximum pause time.

The default exclusive mode admits no persistent mutations between increments.
Its E versions already remain current throughout the cycle, so it skips the
interleaved F-union construction and does not require the optional F descriptor.
The explicit F-closing/seal rules below apply to cycles started with interleaving
enabled. Both modes still require complete replacement authority and cleared
physical protections before reuse. The runtime records this distinction in
[cycle recovery](../../crates/wasmtime/src/runtime/transaction/state.rs#L5253)
and [cycle creation](../../crates/wasmtime/src/runtime/transaction/state.rs#L5857).

## What the October 28 questions require

The [meeting follow-up](2026-10-28-gc-meeting-follow-up.md) is the checklist and
links the timestamped transcript. This document addresses its algorithm and
structure request directly:

| Meeting question | Answer here |
| --- | --- |
| What graph do increments traverse? | Fixed E versions, selected by exact committed cuts; never a sequence of latest reads. |
| Does each discovery require its own log entry? | No. Discoveries, completion bits and cursors share immutable page checkpoints. |
| What makes a batch safe? | Its dependencies precede its committed manifest; destructive reuse additionally needs replacement authority. |
| Is recovery rollback? | Object publication recovery rebuilds accepted state by scanning. Aborted tentative changes and linear-memory undo are separate. |
| Can the table fit in RAM? | The architecture deliberately retains the whole resident object table in RAM. |
| Are reads protected? | E sources, publication evidence and layouts remain retained; application references follow registered-root and admission rules. |
| Where do types come from? | Persisted layout records, object layout IDs and module/runtime rebinding. |
| Does a cycle finish and eventually free garbage? | Fixed-graph progress and later-cycle reclamation have separate arguments below. |
| How much history and pause time does this cost? | The evidence map below separates release measurements from historical component costs; no inferred resource bound. |

The October 28 baseline was exclusive. The
[November 4 candidate](2026-11-04-gc-interleaving-design.md) intentionally recorded
unimplemented obligations at that date. The subsequent
[retained-view implementation report](2026-11-04-retained-view-implementation-results.md)
and current source implement the one-Store MVCC extension. Those status statements
should be read in their historical order.

## Contract: identities, roots and the three cuts

An ObjectId identifies an object, independently of its record address. Updates
create new record versions for that identity. Relocation changes the physical
source of a version without creating an application update. Neither operation
renumbers identities or rewrites running Wasm stack references.

Volatile objects live only in the process. Persistent objects have committed
storage records; their durable lifetime follows persistent roots and accepted
publications. A live scoped/owned host root or volatile bridge can protect a
persistent target without turning the volatile body into a durable object.
After a crash those runtime roots disappear, but a published E root context
continues to protect its captured persistent targets until the cycle resolves.
See [identity and lifetimes](transaction-object-identity-and-lifetimes.md).

The reference contract is closed: safe code gets references from registered
roots, typed reads, allocation and promotion. Root transfers copy valid
references; they cannot resurrect an arbitrary unreachable historical ObjectId.
Root capture covers persistent roots, registered host handles and persistent
targets reached through live volatile objects/bridges. Unsafe reconstruction
retains the embedding caller's lifetime obligations.

| Name | Exact meaning | What it does not authorize |
| --- | --- | --- |
| E | Captured roots plus a committed application cut relative to selected C or genesis. | Replacing current values with E values. |
| F | Exclusive final application cut, frontier and completed survivor union. | Retiring every record that existed before F. |
| C | Validated complete control capture that can replace covered recovery dependencies. | Dropping independent reader, source or unresolved-publication dependencies. |

E/F are not just MVCC timestamps or aggregate commit counts. A
`RetainedObjectCut` records the physical region cohort and storage incarnations,
optional C batch identity and digest, and a map from region/stream to a closed
final log position. `None` explicitly means an empty application suffix at that
cut. A saved nonempty boundary must be found in accepted committed replay.
Each nonempty position encodes storage incarnation, region/stream, log block
and generation, block sequence, next-entry index and final transaction ID
in a 64-byte frame. It ends after a checked final LP, not an arbitrary append
position. Later transactions and newly bound streams may exist; missing E proof
is an error. Counts in the runtime frontier are additional bookkeeping, not the
selector for historical bodies.

The cut is a compact description of publication boundaries, **not an
ObjectId-to-address directory**. Recovery scans retained records to derive the
selected versions and their sources. Current inventories include committed
unrooted publications before root/liveness filtering; otherwise a newly
published then unrooted object could disappear from the post-E accounting.
See [cut capture and validation](../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/retained.rs#L25).

## Contract: marking and the final union

Define `At(E,id)` as the committed version selected at E. `BaseLive(E)` is the
closure of captured roots through those versions. `Marked` means discovered;
`Scanned` means all outgoing slots of that E version have been handled.
`Pending = Marked - Scanned`, with a cursor for partially scanned objects.
These are logical sets, not a requirement for a literal work queue.

```text
discover(id):
    if unseen: mark id and make its E slots pending

mark_increment(budget):
    choose pending work
    prepare/validate its retained E source
    read a slot from that same E version
    discover the child, if any
    advance the parent cursor together with that discovery
    when all slots are handled, mark the parent scanned
    checkpoint at batch/phase boundaries

checkpoint():
    append changed pages and their dependency paths
    persist dependencies before publishing the manifest
    acknowledge the complete manifest; unchanged subtrees remain shared
```

The fixed view matters even for an ordinary pointer move. Initially roots reach
A and B, `A.next = X` and `B.next = null`. GC scans B; a transaction commits
`B.next = X; A.next = null`; GC then scans A. Latest-version traversal misses X.
The E reader sees A's old edge and finds X. Keeping old bytes without selecting
them would not solve this problem.

At exclusive F closing, derive `PostE` from the current committed inventory:
include identities absent from E and identities whose current record version
differs from E. The implementation compares inventories, rather than appending
a redundant GC event for each application read or write. Because committed
publications are retained throughout open marking, this includes new
publications even if they are no longer rooted.

```text
Keep(F) = completed E marks union PostE(F)
for each id in Keep(F): select current committed F record
validate current persistent roots and volatile-to-persistent targets in Keep
publish the complete union with exact F cut and F frontier
only then enter physical maintenance
```

The allocation/birth frontier is an optimization and conservative retention
rule, not a complete definition of PostE. An object allocated while volatile
before E may first become persistent after E, keeping an ID **below** that
frontier. Its first committed publication is absent from E's inventory and
therefore enters PostE. A birth-only test would miss it. Promotion must preserve
identity and cycles and remain failure-atomic; these are application publication
requirements, independent of the GC view-selection rule.

Transactional promotion now uses explicit heap work frames for depth-first
traversal rather than recursive graph descent. It reserves each destination
before visiting children, so aliases and back edges resolve through the same
source-to-destination mapping; in-place promotion retains the source identity.
Children finish before their next sibling, and payload validation/staging runs
in postorder. An attempt-local cached pending-in-place set supports validation
without rebuilding that set for every completed frame. Failure rolls back the
attempt's reservations, mappings and staged in-place changes while preserving
earlier successful work. This changes application graph publication, not the GC
E/F protocol or the original WasmGC collector. See
[promotion traversal](../../crates/wasmtime/src/runtime/transaction/promotion.rs#L195)
and [deep-cycle and rollback regressions](../../crates/wasmtime/src/runtime/transaction/promotion/tests.rs#L1).
The public-API regression seeds and verifies a shared cyclic graph on a 1 MiB
host thread stack; the mixed copied/in-place regression checks failed-child
rollback and repair/retry. The
[completion report](2026-11-09-gc-autopilot-completion-results.md) records the
original pre-GC seed failure and final qualification separately.

F closing reconciles **all** Keep objects into the RAM table with their F
records. Cold recovery may have filtered the current resident table by current
roots, omitting an E-only floating descendant. Copy enumeration must still see
that descendant. Current persistent root checks verify union membership; they
do not replace the fixed E trace with a new traversal of the current persistent
graph. The volatile portion of current root closure is traversed to check its
persistent targets.

Intermediate union manifests deliberately have no F descriptor. A complete E
mark, or a partially published union, does not permit cleanup. Only an
acknowledged complete union bound to F discharges closing. See
[F closing](../../crates/wasmtime/src/runtime/transaction/state/retained_closing.rs#L1).

## Implementation: RAM, durable records and derived state

| Structure or fact | Where it lives | Role and lifetime |
| --- | --- | --- |
| Object table and shared resident mappings | RAM | Whole resident identity/version/source table; rebuilt by accepted-log scan. Source code may call this a directory; it is not a new persisted address map. |
| Ordinary MVCC chains/readers | RAM with underlying committed records | Application visibility and reader lifetimes; distinct from the immutable GC E reader. |
| `RetainedGraphView` and E/current inventories | RAM, derived from retained durable evidence | Historical selected sources, versions and layouts; recreated on recovery. |
| Object bodies, layouts and publication decisions | Main storage/log protocol | Durable facts used to reconstruct both current state and E. Tentative bodies alone are not committed publications. |
| Paged mark entries, cursors, index summaries | Working RAM overlays and appended immutable pages | `SEEN`, `DONE`, pending summaries and per-object progress. |
| Root/frontier/view context trees and manifest | Main-log records | Bind the recoverable checkpoint to its graph and publication cut. |
| `RetainedClosing` keep/delta sets and phase cursors | RAM | Restartable preparation under exclusion; before F sealing recovery rederives them. |
| Relocation certificates and C carriers/envelope | Main-log records | Authenticated source replacement and complete recovery closure. |
| Native allocator states and generations | Durable metadata plus RAM availability | Describe physical allocation/retirement; separate from logical liveness. |

The paged collector uses leaves covering 256 identities and fourteen 16-way
index levels. Byte flags represent seen/done/root state; summaries find pending
work without scanning every leaf. Sparse coverage avoids allocating up to the
highest historical ID. Publishing copies dirty leaves and ancestor paths;
unchanged pages are shared. See
[paged representation](../../crates/wasmtime/src/runtime/transaction/durable_gc/paged.rs#L1).

A large array is not one indivisible mark operation. Its saved cursor identifies
the next slot in the selected E record. Child discovery and the corresponding
parent advance enter the same checkpoint state, so recovery cannot skip an edge
whose discovery was lost. Source preparation validates framing/provenance before
slot reads; interrupted preparation and uncommitted work can repeat. Layout
metadata supplies array element size/kind and the record supplies its length.
See [retained reader](../../crates/wasmtime/src/runtime/transaction/retained_view.rs#L163).

This granularity does not bound all synchronous work. Handle enumeration,
recovery inventory scans, cut construction, MVCC rebasing and F record validation
can take longer than a payload slice. The optional mark-buffer budget covers
collector-owned metadata, not the entire object table, inventories, mappings or
process RAM. There is no new default RAM cap, spill cache or persistent directory.

## Implementation: encodings and type binding

All numeric fields described below use the source's little-endian encoding.
Tags identify the current schema; they are not a compatibility promise.

| Encoding | Concrete current schema |
| --- | --- |
| Runtime context | `RGC6`, exactly 340 bytes: magic [0,4), root count [4,12), roots reference [12,92), frontier reference [92,172), E-view reference [172,252), interleave flag at 252, F-present flag at 253, six reserved zero bytes, optional F reference [260,340). Absent F is all zeros. |
| Context trees | `RGL5` leaves / `RGI5` indexes, with role tags Roots=1, Frontier=2, View=5. Removed directory role tags 3/4 are rejected. Position/coverage and checksums bind tree contents. |
| Page reference | `GcPageRef`, 80 bytes: incarnation, region/chunk/block/generation/offset/length, stream/txid, epoch/sequence, checksum/kind and reserved zeros. It names immutable metadata, not a mutable object location slot. |
| Storage envelopes | `GCP1` for addressed pages, `GCM1` for manifest candidates; the paged collector's manifest payload is `PGC1`. Appended pages alone publish nothing. |
| Retained cut | `RTVIEW01`: region/stream counts, optional baseline identity/digest, scoped incarnations, explicit optional closed stream positions, CRC32. Structural decoding and unfinished-view provenance validation are separate steps. |
| Control closure | `GCCR0004` carrier frames and `GCSL0004` seal envelope. Batch/scope, contiguous ordinals, normalized keys, class counts and digest bind the complete closure. |
| Relocation certificate | `GCRL2`, fixed 264-byte frames. A physical group concatenates complete frames with common epoch/source storage scope and strictly increasing serials; invalid suffixes export no decoded prefix. |
| Object header | `TxObjectHeader`: record length u64, object ID u64, version u32, kind/flags u16 each, layout ID u32. The encoder uses its `repr(C)` header size; the explicit fields occupy offsets 0–28. `TxArrayHeader` adds length u32. |
| Layout record | Numeric magic `0x544c4159` (source label “TLAY”), 36-byte header plus 16-byte struct-field entries. Layout ID u32; kind u16; fingerprint u64; body/element size u32; field count u32; element kind u8; reserved zeros. |

The numeric layout magic is the actual encoded value; its source comment is not
an instruction to write an ASCII string in place of little-endian bytes.
`PersistentTypeKind` tags are Struct=1, Array=2, I31=3, Extern=4, Func=5;
`TraceSlotKind` tags are Scalar=0 and ObjectRef=1. Struct entries record field
index, byte offset, value size and trace kind. Array layouts record element
size/kind. Reference tracing validates the object-value ABI and follows object
references; scalar and inline leaf values do not become graph edges.

Persistent layout IDs survive reopen; runtime Wasmtime type indices need not.
For checked module storage, `bind_module_types` walks the module's registered
types. A candidate layout ID is `0x40000000 + module type index`; types sharing
a registered runtime type reuse its chosen ID. Struct fields use canonical
persistent ABI slots, and arrays use the persistent ABI element size plus their
reference/scalar classification. Registration checks layouts against recovered
metadata. The binding builds both instance-namespace/module-index and runtime
shared-type mappings, then restores recovered objects' runtime type indices
from their persisted layout IDs. An object type outside that module is rejected.

The general object-table helper separately supports kind/fingerprint-based
layout lookup and dynamic IDs; this is not the checked module's primary binding
procedure. Registry insertion checks shape consistency for an existing ID.
Checked reopen verifies the `wasmtime-transaction-module-v2\0` manifest against
the exact Wasm bytes and checks the module namespace. This existing module
manifest is not a side GC log. GC traces stored layouts rather than treating an
old process's runtime type index as a portable type number. Durable function/
extern identities have separate binding rules; retaining their record does not
serialize a process pointer.

Source details: [context codec](../../crates/wasmtime/src/runtime/transaction/state.rs#L254),
[tree roles](../../crates/wasmtime/src/runtime/transaction/durable_gc/context.rs#L25),
[page references](../../crates/wasmtime/src/runtime/transaction/durable_gc/page_store.rs#L17),
[storage framing](../../crates/wasmtime/src/runtime/transaction/persist/gc_pages.rs#L16),
[object header](../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L62),
[layout schema](../../crates/wasmtime/src/runtime/transaction/type_layout.rs#L91),
[type binding](../../crates/wasmtime/src/runtime/transaction/object_table.rs#L376),
[module reopen and type binding](../../crates/wasmtime/src/runtime/transaction/reopen.rs#L196),
and [relocation codec](../../crates/wasmtime/src/runtime/transaction/persist/gc_copy/certificate.rs#L115).

## Implementation: publication, source lineage and physical reuse

Object bytes, their application publication decision, a RAM mapping and GC
replacement authority are distinct. A new body can exist without a committed
application update. A copied body can be durable without yet replacing its
source. RAM installation cannot make either fact durable.

A relocated version preserves its original logical publication lineage.
Recovery validates the source/destination certificate chain, physical scope and
incarnation, then resolves the accepted placement. “Newest address” is not a
version-selection rule. E still selects the same logical version after a move;
F still selects the latest application value. Expected resident mapping/version
checks prevent installing a stale GC copy over a different current mapping.

For an ordinary main-log publication, the storage sequence is:

1. Write the complete data record, flush it and fence.
2. Write its exact log-position (LP) entry, flush it and fence.
3. Write the count that exposes the LP, flush it and fence.

GC checkpoints additionally publish their manifest only after all referenced
pages/dependencies persist. For replacement control authority, all required
carriers precede the final sealed envelope and closure validation. Retirement
then persists allocator retirement metadata before capacity becomes reusable.
The [storage adapter](../../crates/wasmtime/src/runtime/transaction/persist/gc_pages.rs#L262)
and [control schema](../../crates/wasmtime/src/runtime/transaction/persist/gc_control.rs#L973)
make these different publication boundaries concrete.

Current control publication packs whole self-delimiting carrier frames into
physical records. Current relocation publication similarly groups finished
object certificates. These reduce physical publications without weakening
per-object validation or complete-batch checks. A malformed later frame cannot
export a successful decoded prefix. A finished destination waits for group
acknowledgment before RAM alias installation. Any uncertain append or partial
installation requires replay/reconciliation before maintenance continues. See
[control packing](2026-11-09-gc-control-packing-results.md) and
[relocation packing](2026-11-09-gc-relocation-packing-results.md).

An in-process failed final fence deserves special care: mapped memory may show
a visible count whose durability was not acknowledged. The backend stabilizes
observed PGC/relocation header prefixes under the storage lock and fences the
affected regions before using replay to advance authority. A failed stabilization
keeps maintenance blocked. Merely reading the count is insufficient.

“Sequential append” means increasing payload positions within a log extent.
Allocation reuses extents, while counts, links, chunk headers, allocator cells,
generations and region metadata are written at other addresses. This is not a
claim that all file/device writes are sequential, or that copied bytes equal
total write traffic. The [write-cost audit](2026-10-27-gc-write-cost-audit.md#production-write-ledger)
provides the historical accounting discussion; final figures belong in the
reconciled measurement evidence.

All GC pages, contexts, copies and control facts use the existing main storage
protocol. There is no side GC log or new durable object-address index. Old GC
history is normally retired after final capture; a newer mark checkpoint can
still reference older shared pages. Publishing it does not free every older
page, and this design adds no mid-mark physical-history trimming path.

## Reader and admission protection

A logical E pin means retain the selected bodies **and** their accepted
publication proof, selected C baseline and required layouts. A physical source
lease prevents a backing source from being retired while it is in use. Neither
is a substitute for the other. Ordinary MVCC reader lifetimes and pruning rules
are also separate from the immutable retained reader.

Open marking allows ordinary transactions and source leases while withholding
physical retirement, legacy compaction and replacement control capture. Each
maintenance call acquires exclusion; F closing keeps admission closed across
returns until the union is acknowledged, and physical maintenance remains
exclusive. Independent reader/source and unresolved-publication dependencies
must clear before reuse. See
[admission integration](../../crates/wasmtime/src/runtime/transaction/state.rs#L5510)
and [region admission state](../../crates/wasmtime/src/runtime/transaction/region_runtime.rs).

Universal read logging is unnecessary under the closed-reference contract:
typed reads follow an E-protected object or a post-E publication whose targets
were already valid. The source review reported no safe arbitrary-ID resurrection
path; that is an API audit finding, not a formal proof of every embedding.
A new admission path outside that contract would require a new protection
argument before enabling it.

The public entry point is `Store::transaction_persistent_gc`, requiring checked
file-backed module storage and exclusive caller control of its files. Its
selected interleave mode is durable for that cycle; changing the next call's
configuration does not switch a pending cycle's mode. See
[public API contract](../../crates/wasmtime/src/runtime/store/gc.rs#L87).

Supported execution is one attached Store, `transaction-mvcc` for explicitly
interleaved marking, and quiescent host boundaries with no active transaction or
live guest frame at a GC call. The manual GC configuration defaults to exclusive execution. This is not a
parallel marker or multi-Store collector. Stable IDs do not solve the separate
problem of finding roots in suspended frames. Original Wasmtime/WasmGC collector
algorithms remain untouched.

## Three ordinary histories

**Normal commit.** Capture E with A pointing to X and B empty. Mark B. An
application transaction reads valid rooted references, moves X to B and clears
A, then commits through the normal data/publication ordering. Mark A's E version
and discover X. At F, A/B's changed committed versions enter PostE; X belongs to
the E closure. Reconcile all three to current F records: A is empty and B points
to X. Seal that union, publish checked replacement history C, and then retire
covered storage when its remaining protections clear. A cold reopen recovers
the new values and aliases by identity.

**Abort.** The same application transaction stages a move and perhaps allocates
or promotes objects, then traps/aborts before committed publication. Its
tentative records are not accepted PostE publications and do not replace current
values. E marking continues unchanged. Transaction abort handles tentative RAM
state and the existing linear-memory undo mechanism where applicable. Recovery
selects committed publications; it does not restore every old object address.
Abandoned physical allocations still need allocator recovery/cleanup before
reuse; “not committed” is not immediate permission to reuse arbitrary bytes.

**Crash and recovery.** Suppose a large E array has a committed cursor, then
more slots are processed and an application commit succeeds between calls.
If the process exits before the next GC manifest commits, recovery restores the
last committed cursor and repeats the uncommitted work. It also restores current
application state including that successful commit, validates the saved E cut,
and rebuilds E's selected sources. It does not continue the cursor on the new
array version.

Before F sealing, restart rederives closing from durable E and a fresh exclusive
current snapshot; intermediate union state grants no retirement permission.
After an acknowledged complete F seal, the union/F evidence can support later
replacement work without requiring retired E bodies. After a lost acknowledgment,
recovery must rediscover accepted authority rather than guess that publication
failed. In-process uncertain maintenance reloads/reconciles all Keep IDs before
continuing. A normal reopen after final sealing can defer unfinished physical
cleanup to a fresh cycle; a complete mark alone is not an instruction to resume
an old destructive operation. See
[recovery root obligations](../../crates/wasmtime/src/runtime/transaction/state.rs#L5332)
and [maintenance reconciliation](../../crates/wasmtime/src/runtime/transaction/state.rs#L5670).

## Safety, termination and eventual reclamation

**Safety.** Initial usable persistent references lie in the captured root
closure. Typed reads and root transfers preserve valid references. Committed
allocation, update and promotion add their identities to post-E protection.
Hence application-visible persistent objects remain within the E closure plus
PostE. The completed trace discovers the E closure, and F retains that union
using current values. Atomic discovery/cursor checkpoints preserve the argument
across restart. Finally, physical reuse requires durable replacement authority
and cleared dependencies, so an object needed by readers or recovery is not
freed merely because a local mark bit is absent.

**Cycle termination.** The selected E graph and each selected record's slot
count are finite. Discovery is idempotent, cursors advance, and completed work
need not be repeated during a failure-free run. New application updates do not
add edges to that trace. F closes admission, making its inventory and union
finite too. Given continuing maintenance, adequate working/storage capacity and
a sufficiently long interval without failures, marking and exclusive cleanup
can finish. Endless crashes or exhausted storage do not imply a completion bound.

**Eventual reclamation.** Garbage retained conservatively in this cycle can be
absent from the next E closure and unchanged/unpublished after that next E.
Then it is outside the next union. With maintenance continuing, reader/pin and
publication protections eventually released, and replacement/retirement able to
complete, its old storage becomes reclaimable. An object repeatedly republished
or permanently rooted/pinned can remain retained. Logical disappearance from
the inventory and physical block reuse are separate observations; coarse blocks
can remain occupied by other records.

These are protocol arguments with explicit operational assumptions. They do not
establish an unbounded machine-checked refinement of the implementation.

## Counter contract: what the v4 observations measure

The `transaction-gc-interruption-v4` ledger combines several observations with
separate scopes. `run.native_coverage` declares native entry sources, worker
context and exclusions; `primary.scope` states the summary aggregation boundary.
Individual observations also carry their own `scope` strings or coverage fields.
Read those fields for the relevant counter rather than assuming a universal
per-row scope field. They do not turn a sampled ledger into a complete CPU or
device-I/O profile. Observation hooks report existing work and protection decisions; they
do not create durable protocol facts or grant retirement authority.

**Accepted tracing work.** The trace observer records accepted work ordinals
for the same immutable E view, separating captured-root work from object-slot
work. It preserves interval unions so distinct spans and repeated spans can be
compared across failed batches and recovery. A recovered checkpoint can revisit
accepted work that never became durable; repeated ordinals expose that work.
Failed/yielding callbacks and physical decoding/preparation CPU are outside
these ordinals. Ordinals from different views must not be merged as one graph.
The implementation is [trace_measurement.rs](../../crates/wasmtime/src/runtime/transaction/trace_measurement.rs#L1).

**Native recovery work.** Entry observations cover successful bulk, addressed
and committed-cursor entry retrievals in explicit observation contexts, including
workers to which the cohort token is propagated. A successful retrieval counts
even if a later validation/reduction fails; bulk retrieval can fetch entries
that ordinary replay never reaches. Unique physical entry identities and repeated
visits are reported separately. An observer CRC match means that retrieved
entry's CRC matched, not that its payload or transaction was accepted.

Parsed/final-LP commit visits, publication and winner reduction, nonobject
reduction, hydration and materialization have separate counters. Attempts and
successful returns are distinct where recorded. Repeated visits are work, not
counts of distinct application commits or publications. This coverage excludes
headers and other nonentry physical I/O, work outside the observation interval,
unpropagated threads, and original GC graph tracing. It therefore cannot stand
in for total recovery CPU or total storage traffic. See
[coverage and native counters](../../crates/wasmtime/src/runtime/transaction/recovery_measurement.rs#L42).

**Physical protection census.** A read-only host-boundary capture inventories
all active/sealed native payload extents. Free/retired space and allocator
metadata are outside that payload census. It combines current resident source
versions, E source versions while E is protected, selected PGC dependencies,
selected C seal/carrier/copy closure, uncovered LP protection, and source
registry/reader/intent guards. Causes overlap, so their bytes cannot simply be
summed. Current means the resident winner, not a new reachability proof.

The E-source getter is valid only while that E view remains protected. A
retained index still allocated in RAM does not extend a durable source's
protected lifetime. After protection ends, the census must not classify an old
source as E-protected just because process-local metadata survives.

Native capture explicitly reports `exact: false` and fine-cause coverage flags:
complete payload enumeration does not imply exact attribution of every reason.
Unselected/in-progress control history, opaque dependencies, layout/nonobject
requirements and unproven versions retain unknown/conservative classifications.
All unknown-role flags, including those in source-strong observations, remain
explicit. A record lacking a known reference is **not** thereby garbage. Any
claim of reclaimability needs the existing completed-mark, log-coverage and
source-retirement checks. See
[protection capture](../../crates/wasmtime/src/runtime/transaction/durable_gc_interruption_measurement_tests/protection_capture.rs#L1)
and [accounting rules](../../crates/wasmtime/src/runtime/transaction/durable_gc_interruption_measurement_tests/protection.rs#L1).

**Operational retirement.** The retirement observer records actual decisions
on existing retirement paths. Its retired-byte total deduplicates actual
`retired` events by physical identity, including incarnation, region, chunk and
generation. It is not a sum of all predicate-probe bytes. Repeated record probes
measure repeated work; per-decision extent sets overlap and do not partition
storage. Backend refusal, guard blockage and uncertain errors do not count as
retirement. Reader/source/intent guards can be aggregated without claiming an
exact fine cause. A native guard/reuse regression exercises a real reader lease,
its clone, retirement after release, and physical reuse. See
[retirement observation](../../crates/wasmtime/src/runtime/transaction/protection_measurement.rs#L1).

Phase-exit evidence covers actual process exits at closing, F sealed,
relocation and retirement, followed by cold reopen checks. Failed-batch evidence
also distinguishes accepted work revisited after recovery. The
[completion results](2026-11-09-gc-autopilot-completion-results.md) provide the
release matrix and its source bindings; these finite histories do not establish
power-loss behavior or an unbounded failure guarantee.

## Evidence map and measurement limits

Finite models and runtime qualification cover reference moves, promotion below
the birth frontier,
typed host handoff, aborts, interrupted checkpoints, process exits around F,
cold reopen, relocation/control fault boundaries and later-cycle collection.
They support those scenarios rather than universal timing, capacity,
device power-loss or all-API correctness claims.

The evidence sources answer different questions:

| Question | Source and interpretation |
| --- | --- |
| Retained E, prepared-source and closing RAM | [Automatic-maintenance RAM accounting](2026-11-04-automatic-gc-results.md#retained-view-ram-accounting) records occupied inline lower bounds, scoped allocator-origin deltas and closing samples. Lower bounds exclude tree nodes/slack, spare capacity, shared targets, mappings, the resident table and separate GC buffers. Closing maxima need not coexist and do not measure an isolated F-exclusive peak. |
| Resident table and whole-run heap context | [Historical memory profiles](2026-10-27-gc-memory-costs.md) distinguish requested allocation origins, phase windows, post-Store retention and process context. They predate the retained-view extension and cannot supply its current component/RSS totals. |
| Exclusive component costs and control publication | [Control packing measurements](2026-11-09-gc-control-packing-results.md#matched-finite-measurements) and the [automatic-maintenance report](2026-11-04-automatic-gc-results.md#retained-view-ram-accounting) record their own synchronous/exclusive cost scopes. Summed exclusive API time excludes host gaps; it is not isolated F time or a hard pause bound. |
| Copy preparation/publication and write costs | [Relocation packing observations](2026-11-09-gc-relocation-packing-results.md#matched-observations), [control packing](2026-11-09-gc-control-packing-results.md#implementation) and the [write-cost audit](2026-10-27-gc-write-cost-audit.md#production-write-ledger) distinguish copied payload, publication overhead and native metadata ordering. These do not measure device write amplification. |
| Current recovery/history/protection/retirement | The fresh v4 release matrices measure their declared physical census, selected dependencies, scoped native visits, accepted tracing work, PGC attempts and actual retirement events. The counter contract above defines their units, overlaps and unknowns. |
| Fresh release timings and append payload | Release matrices measure total GC/open API calls, maximum call duration and public metadata-append payload. They do not add component RSS, exclusive subphase timing or total/device-write measurements. |

These are distinct source-bound experiments with different builds, settings,
workloads and instrumentation. Historical RAM, component timing and write
measurements remain useful evidence for their stated configurations; they must
not be combined with new release rows as one matched experiment or relabeled as
fresh release results. The [retained-view implementation report](2026-11-04-retained-view-implementation-results.md)
and [earlier recovery/history report](2026-11-09-gc-recovery-history-results.md)
provide the implementation and qualification history.

Automatic scheduling remains an implementation layer over this protocol. Its
default GC configuration selects interleaving when built with MVCC, unlike the
manual configuration's default. It advances maintenance at outer typed/untyped
call boundaries; unsafe raw calls are outside that automatic rooting/collection
path. Pressure watermarks are advisory samples, not reservations. Scheduling
does not remove exclusive phases or create a hard space/pause guarantee. See
[scheduler contract](../../crates/wasmtime/src/runtime/store/transaction_gc_schedule.rs#L8).

### Scoped observations and residual global unknowns

Legacy `snapshot.unavailable` global totals remain null; their reason string
distinguishes those global unknowns from the available scoped observations.
Accepted logical trace spans/repeats, native entry and reduction visits, isolated
PGC-attempt observations, physical protection and operational retirement each
have their own coverage and validity contract. They answer narrower questions
than a complete global live/obsolete/reclaimable-byte partition or total replay
CPU. Neither a null legacy field nor a populated new counter changes the
other's scope.

Unknown dependency roles and incomplete fine-cause attribution remain explicit.
An isolated append-only PGC attempt can have exact scoped production accounting
without making all failed-attempt bytes globally attributable. A selected PGC
closure can be known without completing all object/layout/control/reader
requirements. Native visits can be observed without measuring nonentry I/O or
all CPU. Physical history/protection census and actual retirement observations
must retain these distinctions; unreferenced never means garbage by default.

### Release evidence

The [completion results](2026-11-09-gc-autopilot-completion-results.md) report
release qualification and the fresh matrices; the associated
[evidence directory](gc-evidence/2026-11-09-autopilot-completion/) holds their
ledgers and source bindings. Read successful/ignored suite counts and build
configuration from that report rather than combining counts from historical
runs. Library suite totals and release-cell outcomes, including setup failures
before GC and qualification after fixes, belong to that report. Debug
measurement qualification does not establish completion of release qualification. The fresh measurements cover total GC/open API calls, maximum call,
public metadata-append payload and physical history/protection/retirement,
with the scoped tracing/native/attempt observations described above.

Historical RAM, exclusive-component and copy/write measurements remain in the
separately linked reports. The release matrix makes no new component RSS or
device-write claim. This division preserves both the available scoped evidence
and the residual global unknowns.
