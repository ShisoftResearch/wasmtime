# Bounded object directory and recovery contract

> Historical direction, superseded by the user's explicit request to drop the
> radix directory and object-table caching, and to measure GC/recovery buffers
> before imposing bounds. Follow the revised completion plan. This file preserves
> prior evidence/design history; it is not the current implementation target.


Date: 2026-10-26. Status: milestone 3 implementation in progress. The initial
cache/lease gate independently passed all 32 expected outcomes before dependent
runtime work. Separate component checks passed for proposed spill/reservation
protocols, but their joint object/root/floor checkpoint gate remains pending.
This contract does not establish implementation or measurement evidence.
Milestone 2 qualification is recorded in its separate validation report.
The stable-key format in the [incremental directory contract](2026-10-26-incremental-directory-contract.md)
is unchanged by this proposal.

This sidecar owns only this file. Inspection of runtime sources was read-only;
no Cargo, runtime changes, staging, or commits accompany it. The
[resource/write ledger](2026-10-26-gc-resource-write-ledger.md) supplies the
allocation inventory and the 46 production `live_slot` expressions in 41
functions. Paths below are relative to `crates/wasmtime/src/runtime/`;
`T/` means `transaction/`, and `R/` means `vm/memory/tmemory/recovery/`.
Function names, rather than moving line numbers, identify integration seams.

## Required outcome and authority boundaries

A fixed admitted working set must use bounded object metadata, source handles,
decoded payload, overlay, and version-bookkeeping memory as persistent object
count, sparse maximum ID, historical updates, and cache churn increase. Every
required allocation has an owner, reservation, and capacity failure path.
Startup must validate recovery without installing every current object into
`ObjectTableSlots` or `ObjectHeap`. Runtime access must actually evict clean
persistent metadata and handles; an implementation that merely skips the startup
loader or retains everything after first touch fails this contract.

Separate five kinds of state:

| State | Authority and lifetime |
| --- | --- |
| Committed current identity | Validated immutable directory plus exact committed application/relocation tail and deletion authority. Cache residency is irrelevant to existence. |
| Active transaction state | Volatile/new/promoting objects, staged payloads, permissions, pending publications and undo. Explicit admission budgets and pins; cannot be discarded as cache. |
| Version and allocation floors | Allocation frontier, directory frontier, per-key record/root reservation maxima, and concurrency versions. Include deleted and aborted identities. Independent of current-object residency. |
| VM bindings and types | Live aliases, bridges, engine type roots and checked-module bindings. Stable process identity; only backing leases depend on cache residency. |
| Derived cache/index | Bounded resident slots/records and rebuildable external indexes. Eviction changes neither committed authority nor any identity/version floor. |

Authoritative lookup returns `Result<Option<T>>`: `None` requires a valid
negative proof under the selected complete authority. Missing index files,
unknown schema, I/O errors, invalid prefixes/counts, stale generations, and
missing layouts are errors. Do not translate them to `false`, missing, dangling,
or volatile through `.ok()`, `is_ok_and`, or `let Ok(..) else`. Resident-only
queries must say so in their names and may not authorize deletion or retirement.

The existing quiescent collection/publication protocol remains. No concurrent
collector is introduced. A read admitted outside a transaction still needs a
read permit against maintenance; `&self` alone supplies no concurrency proof.
An owned persistent read guard retains a child admission/permission permit until
drop; alternatively its type must borrow that permit for its entire lifetime.
It cannot outlive the permission merely because its source mapping is still live.

## Safe Rust read and cache interfaces

The following signatures are an implementation sketch, not existing APIs.
`ObjectMetadata` is a small owned descriptor containing object ID, kind, layout,
directory version, record version, persistence/workspace domain and authority
revision. A persistent descriptor carries a raw `DirectorySourceRef`, not a
decoded payload or one mapping `Arc` per persisted object. Pending objects use
an explicitly tagged active-state descriptor instead.

```rust
impl ObjectTable {
    fn resident_slot(&self, id: ObjectId) -> Option<&ObjectTableSlot>;
    fn object_metadata(&self, id: ObjectId) -> Result<Option<ObjectMetadata>>;
    fn persistent_exists(&self, id: ObjectId) -> Result<bool>;
    fn acquire_record<'a>(
        &'a self, id: ObjectId, admission: &ReadAdmission,
        budget: &mut AccessBudget,
    ) -> Result<Option<RecordRead<'a>>>;
    fn evict_persistent_step(
        &self, cursor: &mut EvictionCursor, budget: WorkBudget,
    ) -> Result<EvictionProgress>;
}

enum RecordRead<'a> {
    Volatile(VolatileRecordRead<'a>), // borrows an admitted active heap record
    Persistent(PersistentRecordGuard), // owns descriptor, source lease, quota
}

impl RecordRead<'_> {
    fn metadata(&self) -> &ObjectMetadata;
    fn read_range(&self, offset: u64, out: &mut [u8]) -> Result<()>;
    fn trace_step(&self, cursor: &mut EdgeCursor, budget: WorkBudget)
        -> Result<EdgeProgress>;
    fn decode_owned(&self, reservation: PayloadReservation)
        -> Result<ChargedPayload>;
}
```

Use a separate `Mutex<PersistentRecordCache>` for derived persistent cache state;
keep volatile/mutable slots behind existing `&mut ObjectTable` mutation paths.
`object_metadata(&self)` may bypass cache insertion entirely on a miss.
`acquire_record(&self)` returns an owned immutable guard after releasing the
cache mutex, or a lifetime-bound volatile view. It never returns a borrowed slot
from inside a mutex. Mutations replace immutable cache entries; they cannot
modify an outstanding reader's descriptor/backing in place. No `UnsafeCell`,
borrow-to-mutable cast, raw-pointer cache, or new unsafe code is needed.

Selection order is active local/promotion state, committed runtime overlay or
tombstone, external tail index, then immutable base. Snapshot reads select their
MVCC visible version first. Query the base raw descriptor only if it wins this
selection; never materialize a superseded base source before checking overlays.
`PersistentWinnerDirectory` therefore needs raw `get_metadata` and raw
`next_candidate` operations in addition to its current materializing `get` and
`next_after`; both `FileObjectDirectory` and `SnapshotDirectory` must implement
them without an object-source read. Iteration yields tombstones as charged steps.

Persistent cache cells live in preallocated, capacity-limited slabs plus a
bounded ID-to-cell index. A fixed-capacity open-addressed index and clock hand
avoid growing BTree nodes or an unbounded LRU history. Account the empty slab,
tombstones, hash capacity and replacement scratch, not just occupied entries.
Eviction is limited by inspected cells, released bytes and released leases.
It clears only clean derived persistent cells with no outstanding guard.
It must not call `free`, `clear_live_slot_for_volatile_gc`, or logical deletion.

The current `ObjectHeap::records: Vec<Option<ObjectRecord>>` grows even after
discard. Replace persistent record history with bounded reusable cells, using
an internal index-plus-generation `TxRecordHandle` encoding or an equivalently
checked opaque key. Validate both components on every access; increment before
reuse; exhausted generation cells are disabled and eventually return capacity
failure, never wrap or grow the table. Do not use full `compact_records` plus a
global handle remap to make room. Persistent guards may instead own descriptors
directly, avoiding a heap handle on cache misses. Volatile record storage has a
separate admitted active-state byte/cell limit and bounded free/reuse path.

No source slice escapes `read_range` or an existing mapped-slice callback.
Check encoded record length, checked range arithmetic, schema counts and decode
capacity before a backend allocation or record-sized mapping request. Field and
array/edge reads use bounded ranges through `ObjectHeap::with_record_range`
and a source-range adapter; full record CRC/shape validation is a resumable pass
bound to the exact immutable source identity. Unvalidated bytes cannot be used
as absence/reclamation evidence. Reuse prior validated-source certificates only
for the same incarnation, region, generation, extent and framing identity.

`payload`, `current_payload_snapshot`, `read_object_payload`, and MVCC fallbacks
cannot keep returning arbitrary cloned `ObjectPayload` values while claiming a
live-memory bound. Migrate scalable paths to range reads or `ChargedPayload`,
which owns its reservation until dropped or transferred into a charged workspace
or version cell. Its clone is fallible and reserves the extra payload; it cannot
expose an uncharged consuming conversion. Full decode is allowed only after a
size preflight within the admitted transaction/payload budget. Large records
remain readable by ranges; a giant requested mutable payload may return an
explicit capacity error before mutation. Existing eager compatibility helpers
need enforced size/output limits and must not be a cache-miss fallback.

## Source leases, aliases, types, and pins

`PersistentObjectRecordSource` currently holds a mapping `Arc` and a location;
this alone does not prove an extent cannot be retired/reused. Introduce an
owned `SourceLease` with exact incarnation/region/chunk/generation/span and a
runtime-managed pin entry. Register it under the same admission/retirement
interlock that validates the winning descriptor. A retired-generation test and
pin increment must be atomic with respect to retirement, not check-then-pin.
Returned record guards retain that lease even after cache replacement. Separate
virtual mapping retention, resident mapping pages and extent pins in accounting.

The concrete interlock is `T/region_runtime.rs::GcCoordinationState` behind
`gc_state`, already used by `ensure_quiescent_cleaner_admission`. Preserve its
existing conditions (`gc_active`, `durable_gc_pending`, exactly one attached
Store, and zero active user commits), and extend the physical retirement/reuse
path with exact generation/span guard checks under that **same** mutex. An
independent pin mutex followed by a later admission check leaves a race.
Centralize register/release/retire reservation transitions in a bounded source
guard registry owned by `gc_state`; idle VM bindings are not registry entries.

An implementable split is `acquire_source_lease(descriptor, permit)` and
`prepare_physical_reuse(target, proof) -> Result<PhysicalReusePermit>`. Acquisition
registers a bounded pending lease while checking admission/revision and that
the exact target is not retiring. Validate physical generation/framing before
using bytes; failure drops the pending lease. Preparation checks existing
quiescent admission, exact dependency proof and all overlapping guards, then
marks the target unavailable to new leases under `gc_state`. The owned reuse
permit maintains that exclusion while backend retirement/reuse I/O runs outside
the mutex. Error or lost acknowledgement retains exclusion until generation
rediscovery resolves the outcome; dropping an unresolved permit cannot reopen
the range. Every production physical retire/reuse caller must consume this
permit, including cleanup/retry paths, not just the normal cleaner callback.
Unrelated source guards and maintenance validation cursors remain legal; release
the old target guard before preparing its retirement. A global “no guards” check
on every maintenance phase would wrongly block its own source validation.

Use RAII permits with bounded pin-table capacity. Pin acquisition reserves table
space first; failure leaves authority unchanged. Release does not perform I/O or
scan records. Cleaner release phases must check both cached and uncached guard
leases before physical retirement. Dropping a cache cell is not proof all source
users disappeared. An uncertain relocation/publication retains old/attempted
dependencies until exact-head rediscovery resolves the outcome.

| Pin class | Eviction and release rule |
| --- | --- |
| Host aliases and persistent raw refs | Bind stable `ObjectId` and type identity, not a resident slot/record handle. Idle aliases need no backing pin after the split; every actual read acquires one. |
| Volatile bridges, newly allocated objects, promotion reservations | Active mutable state remains pinned through success/rollback; bridge identity and traversal marks survive persistent cache eviction. |
| Active or suspended workspaces, staged writes, prepared commit and undo | Charge payload, metadata, old/new source leases and pending results before admission; retain until terminal cleanup finishes. A suspended workspace is not idle cache. |
| Default read/write authority | Follow existing granule permissions; a metadata refresh must not manufacture or bypass permission. |
| MVCC snapshots and prepared/pending versions | Keep every snapshot-visible predecessor and pending/rollback dependency, even when current winner differs. Eviction cannot advance the pruning horizon. |
| Copy/rebase/validation cursor | Hold exact source/root authority until its bounded step/transition releases it; charge simultaneous old/new views. |

Keep `transaction_ref_handles_to_objects`, reverse aliases and bridge maps in a
separate bounded `VmBindings` owner. `object_id_for_transaction_ref_handle` must
resolve authoritative metadata after metadata eviction. Split
`known_object_id_for_transaction_ref_handle` into an identity-only map probe
and fallible authoritative resolution; migrate callers that need liveness.
Stable VM reference words cannot be silently rebound on cell reuse. Retire alias
bindings only after root/guest/workspace lifecycle evidence says no user remains;
otherwise return binding-capacity pressure. Allocate transaction-reference words
monotonically without wrapping; a scalar exhausted frontier prevents ABA without
an ever-growing retired-range history. Do not confuse these VM words with
reusable generation-checked internal record handles.

Move per-object `runtime_type_index` overrides out of evictable slots. Resolve
ordinary bindings from checked module namespace/layout fingerprint to a rooted
engine type; use `RegisteredType` ownership (or existing equivalent type owner),
not a bare `VMSharedTypeIndex` that can outlive its registry root. Active overrides
need a bounded binding entry retained while their identity is observable. Layout
and fingerprint indexes become paged sources with bounded decoded-layout cache;
schemas with many fields need range/field cursors or an enforced schema admission
limit. Preserve schema equality checks on refresh. Do not clone the full
`TypeLayoutRegistry` to satisfy a miss or lose a type override at installation.

## Bounded overlay, tombstones, and version floors

Use a common fixed-page external index implementation for runtime overlays,
version floors, root bindings, inactive stream descriptors and recovery winners.
A concrete first choice is a COW B+tree with fixed-size canonical keys/values,
bounded height `H`, and a configured page cache. Encode tagged object/root/
granule keys into a fixed checked representation; large root sets are individual
`(root_key, object_id)` records, not a vector in one value. Layout bodies and
variable payloads use separate range-addressed blobs. Reject configured height,
extent or scratch quotas before exceeding them.

Maintain one published process-local root and at most one staged replacement
root per index, plus one fixed mutation/merge workspace. Lookup touches at most
`H` pages; a split/merge operation exposes explicit continuation state and
reserved worst-case path space. Serializing publication of the small root avoids
an unbounded list of LSM runs and an ever-growing multiway merge heap. A small
byte-capped memtable is permitted only with a separately reserved freeze buffer;
on pressure, finish its bounded spill before admitting further mutations. There
is no emergency unbounded map. Free-list/index maintenance and old-page release
are bounded steps and charged to disk quota, including failures.

The external mutable index is derived state, not new durable authority. For
committed winners/tombstones it retains exact checkpoint/log/liveness provenance.
If scratch is lost during execution, fail access and rebuild under excluded
admission from retained authority; do not use the older base as a substitute.
The base/tail switch installs a verified complete new root, then incrementally
retires old cache/index pages and descriptors. Preserve the existing
`rebase_committed_persistent_winner_directory` and exact previous/attempted-head
resolution: failure before publication must not overwrite newer runtime versions.
Do not prune a tombstone while an older base or retained run can still expose its
object. Spill lookup selects metadata before any backing-source materialization.

Version floors require independent treatment. Preserve per-key `u32` record and
root versions; do not silently replace them with a global counter that exhausts
all objects after unrelated churn. For each object/root key:

```
next = checked_add(max(committed_version, resident_floor, spilled_floor), 1)
```

Within one running authority epoch, an absent committed object does not imply
zero floor. Abort releases the active
reservation owner but keeps its burned maximum. GC deletion, cache eviction,
checkpoint rebase, and scratch consolidation cannot lower the maximum. Identity
allocation and directory frontiers remain independent monotone scalars; neither
is reconstructed from maximum live ID or maximum live version. Deduplicate
reservation requests within the admitted transaction budget; replace the current
unbounded `collect::<BTreeSet<_>>()` and returned all-key map with bounded batches
or cursor-owned charged results. Overflow fails before handing out a token.

The first cache/lease increment retains existing durability semantics. Its
resident floor maps may be capacity-limited, but they are volatile and **do not
survive a crash**. Recovery reconstructs only what existing committed manifests,
retained logs and their frontiers establish; it cannot infer an unrecorded aborted
reservation. The initial model must discard process-local maps, caches, bindings,
permits and MVCC/transaction state on crash, and invalidate old process tokens.
It must not assume monotonicity of an unrecorded burned floor across that reset
or silently import the later reservation journal. Floors cannot decrease across
eviction/rebase/abort within the live epoch. Existing durable no-conflict,
committed-version and allocation-frontier recovery requirements still apply.

Choose durable reservation authority for this proposal: introduce a separately
versioned main-log maintenance record for reservation blocks, containing exact
key and upper version/ID bound, incarnation, serial and checksum. Persist and
fence it before returning any token that could escape or cause persistent writes.
Unused tokens, including a lost acknowledgement, are burned through that bound.
Small per-key blocks amortize writes; their caches are capped and their floors
spill to the external index. This strengthens restart handling explicitly rather
than relying on process-local maps surviving a crash. It is a new protocol and
requires the separate reservation-durability gate B below. It is not a prerequisite
or an assumed existing guarantee for the initial cache/lease gate A, and is not
an unreviewed change to M2 or object framing.

A versioned future checkpoint extension must bind a floor-index root and exact
reservation-log cut together with object/root authority and allocation/directory
frontiers. Persist dependency pages before the checkpoint LP. Only then can
covered reservation log records be reclaimed, including floors for deleted and
never-committed IDs. Old readers must reject the unsupported extension; old v1/v2
checkpoints remain readable and seed floors from retained authoritative records.
Do not invent prior-process unrecorded burns when importing an old file. The
new no-reuse-across-restart guarantee starts at activation of reservation logging.
Root-set replacement/commit and reservation burning are different operations;
an object-only checkpoint cannot discard root-version authority.

Concurrency `granule_versions`, terminal/conflict transaction sets, stream lease
sets and deferred undo queues also need caps or external indexing. Never drop a
version while an active read can validate against it. Use monotone transaction
retirement frontiers only where a proof discharges every earlier transaction;
otherwise spill exceptions. Required live locks/workspaces are admitted pins,
not silently evictable historical metadata.

## MVCC and default configuration agreement

Share directory metadata, range reads, source leases, binding rules and budgets
between configurations. The default path selects the committed current record
under its existing permission rules. MVCC selects `VersionChain::read_visible`
under the coordinator's snapshot/horizon protocol. Represent a retained object
version as an immutable record descriptor plus source lease, or a charged owned
payload for unpublished/volatile state. A committed record must be durable and
leased before a version cell replaces its owned payload. Snapshot-visible old
sources remain protected after current relocation and cache eviction.

`MvccRuntime::read_object` currently executes the fallback under the domain mutex;
do not add directory/cache mutex acquisition in the reverse order through that
callback. First coherent migration supplies a pre-acquired baseline record guard
and rechecks the version table under its mutex, discarding the baseline if a
chain now exists. Preparation similarly pre-reserves payload/source/version cells,
then revalidates before installing. Define and test lock order: admission,
reservation/metadata authority, directory snapshot, source-pin registry, then
short cache/domain operations with no nested cache/domain I/O callbacks. Drop
these locks before disk I/O; reacquire and check authority revision or yield.
Bound retries rather than spinning under writer churn.

`MvccPruneBudget` must count inspected versions and freed bytes, not just chains;
a single hot chain can otherwise drain unbounded history in one call. Preserve
the horizon-visible predecessor and every pending/visible version. Pending commit
and snapshot registrations have independent admitted capacities. Enforce pressure
before preparing an extra retained version; a long-lived snapshot can stall
writers, but cannot force unsafe pruning. Explicitly report the stalled pin.

Replace `MvccRebasePlan::expected_objects` payload-vector cloning with a
barrier-bound key/version/source cursor. Compare one version or bounded payload
range per step while the barrier excludes invalidation. The validated plan is
an epoch/cursor certificate, not a whole-object snapshot copy. Process nonobject
version chains under the same byte/version budgets; object caching alone cannot
bound all six MVCC domains.

## Existing hook migration, covering the 46-slot inventory

These groups name all 41 functions in the ledger; two trace calls and five update
calls explain the larger expression count. Tests must audit callers above these
seams too, including visibility, store, GC rooting and VM access helpers.

| Existing hook(s) | Required replacement |
| --- | --- |
| `T/object_table.rs::refresh_persistent_object_from_shared_directory` | Metadata/source revision comparison; optionally replace a bounded clean cache cell. Refresh must not force permanent slot installation. |
| `associate_live_gc_ref_for_transaction_bridge`, `transaction_ref_handle_for_object_id_avoiding`, `associate_transaction_ref_handle_for_object_id`, `object_id_for_transaction_ref_handle`, `known_object_id_for_transaction_ref_handle` | Separate stable bindings from residency; fallible authoritative liveness and pin volatile/promoting targets. |
| `live_bridge_gc_ref_lookup_for_object_id`, `persistent_ref_abi_for_object_id`, `live_bridge_ref_abi_for_object_id`, `persistent_object_id_for_raw_ref`, `contains_persistent_object` | Classify with metadata. Split resident probe from existence and propagate errors through all callers. |
| `next_gc_visit_candidate` | Volatile marks stay with active slots; persistent visitation uses the paged collector/frontier, not one resident mark per visited object. |
| `reconcile_directory_slots_step`, `discard_obsolete_directory_records_step`, `discard_obsolete_chunk_records_step` | Iterate only bounded cache/record cells, respect guards and generation leases; do not load absent cells to reconcile them. |
| `kind`, `runtime_type_index`, `set_runtime_type_index`, `version`, `is_persistent` | Owned metadata/type-binding lookup; mutations of bindings survive eviction. Keep logical, record, source-generation and concurrency versions distinct. |
| `payload`, `install_current_payload_snapshot`, `trace_persistent_slot`, `trace_runtime_slot`, `trace_object_ids` | Guarded reads; one-edge/range tracing; charged full decode only. Classify child without loading its record. Keep shared-current installation prohibition. |
| `update_payload`, `granule_id`, `object_pending_publication` | Acquire one stable metadata/record guard instead of five slot reads; reserve active payload/metadata before mutation and preserve workspace-shared identity. |
| `persistent_object_pending_publication_from_payload_with_record_version_inner`, `persistent_gc_copy_publication_with_record_version`, `committed_mapped_persistent_publication_entry`, `install_persistent_gc_copied_publication` | Pin through version reservation/encoding/publication. Cache failure after commit cannot roll authority back. Physical relocation preserves record/logical versions. |
| `validate_persistent_payload_refs_with_pending`, `is_workspace_shared_volatile`, `free` | Pending promotions precede committed metadata. Cache eviction is separate from real free/rollback and never retires alias identity. |
| `T/promotion.rs::PromotionAttempt::rollback`, `promote_transaction_object_graph_in_attempt` | Keep active source/reservation guards through rollback or publish; no skipped cleanup on eviction. |
| `T/state.rs::read_object_payload`, `persistent_gc_commit_delta` | Preserve snapshot/current routing and permissions; replace swallowed slot errors and skipped unloaded edges with authoritative metadata results. |
| `T/object_gc.rs::PersistentObjectMarker::mark_step`, `seed_root` | Distinguish missing, nonpersistent and lookup error; resident miss is not an invalid root/edge. Legacy full-graph reports need explicit bounded compatibility limits. |

Additional exact hooks outside those 46 calls are mandatory:

| Area and hook | Work required |
| --- | --- |
| `T/object_heap.rs::install_mapped_persistent_record_from_source`, `with_record_range`, `payload`, `discard_unreferenced_record`, `compact_records` | Range-backed leased views, charged decoding, bounded cell reuse/destruction; remove history-sized persistent handle vector and compaction dependency. |
| `T/object_table.rs::initialize_external_persistent_directory`, `load_external_directory_step`, `current_payload_snapshot`, `next_gc_slot` | Initialize authority/frontiers without eagerly loading all winners. Cursor validation uses raw directory metadata and transient leased source ranges; resident enumeration is not whole-heap enumeration. |
| `T/state.rs::install_recovered_external_objects`, `recover_gc_maintenance_directory`, `RuntimeGcGraph::edge_at` | Replace loader drain and all-slot edge loop with recovery/edge-validation cursor; demand access/GC does not populate all visited objects. Preserve proof completion before admission/reclamation. |
| `T/state.rs::acquire_object_read`, `acquire_object_write`, `stage_object_payload`, `prepare_mvcc_object_payload_publications` and `T/visibility.rs` object reads | Acquire permissions, select visible guard, reserve active bytes, and transfer ownership without uncharged payload clones. |
| `T/region_runtime.rs::reserve_persistent_object_metadata`, `reserve_persistent_object_record_versions`, `reserve_persistent_root_versions`, `persistent_object_version` | Bounded pending reservations, durable floor batches and spilled lookups including absent/burned IDs. |
| `install_persistent_object_directory_entries_with_version_policy`, `PersistentObjectDirectoryState::get/remove`, `next_persistent_directory_candidate` | Atomic prepared overlay update, tombstones and external spill with provenance; no allocation failure after LP can erase the committed change. |
| `install_external_persistent_winner_directory`, `rebase_committed_persistent_winner_directory`, `drain_rebased_directory_step` | Root swap, old/new budget reservation, bounded teardown and floor preservation. Retain every burned value not covered by durable floor authority. |
| `T/mvcc/domains.rs::read_object`, `MvccPrepareGuard::prepare_object`, `T/mvcc/version_chain.rs::prune_for_horizon`, `T/mvcc/gc.rs::validate_rebase_state`, `validate_current_objects`, `prune_versions` | Descriptor-backed visible versions, pre-acquired fallback, charged prepare, version/byte pruning cursor and streaming barrier rebase. |
| `store.rs::StoreOpaque::transaction_open_file_backed_storage_for_test` checked-module recovery branch; `store/gc.rs::collect_persistent_transaction_objects` | Keep external recovery handles through installation; stream roots/frontiers instead of all-object/all-root vectors. Bounded object-cache reservations are aggregate across attached stores. |

## Recovery and the remaining metadata owners

Expose a `RecoverySession::step(WorkBudget) -> Result<RecoveryProgress>` whose
owned continuations cover discovery, closed-transaction scan, sorted reduction,
source validation, rollback, root/layout installation and final admission.
Charge bytes, records, block probes, versions, releases and callback outputs.
The outer scalable API may not drain `while !step(..) {}` internally. An explicit
synchronous open wrapper can drive the session but must document total startup
time; it still must obey the session's peak memory/quota contract.

`R/directory_replay.rs::{discover,replay,replay_stream}` and
`R/object_index.rs::ObjectReplayBuilder::finish` currently drain stages; split
their state machines without changing ordering: select latest manifest before
decode, validate complete metadata coverage, apply committed tail/relocation
redirects before source reads, reject equal-version conflicting ordinary origins,
then validate only current sources and edges. Complete ordinal traversal visits
all positive-count radix children. Repeated `DirectoryRoot::validate` remains
one root read; it must never recursively drain the closure per lookup/step.

The following are part of full M3, not optional follow-up exemptions:

| Owner / existing seam | Required bounded representation or enforced admission |
| --- | --- |
| `vm/memory/tmemory/recovery.rs::discover_region`, `R/committed_scan.rs::RecoveryLogIndex` and its `RecoveredStream` adapter | External stream/block descriptor index and fixed-window coverage checks; preserve sequence/generation validation. No vector of all blocks per stream. |
| `recover_region_with_options`, `RecoveredRegion::merge_region_set`, `T/persist_region_set.rs` recovery | Retain winner/frontier/root/nonobject indexes through consumers. Remove final `winners.push`, classified object/root vectors and parallel output accumulation from scalable mode. Share one global worker/buffer allowance across regions. |
| `R/external_index.rs`, `external_records.rs`, `object_index.rs` | Configured sort/merge buffers, fixed number of open readers, numeric run descriptors, resumable merge/final validation, quota including both merge inputs/output and stale failed workspaces. |
| `PendingTransaction`, `CommittedStreamCursor`, undo recovery outputs | Two-pass closed-LP scan and bounded reverse/version rollback index. Apply undo in required order via bounded ranges; never collect a whole giant transaction or its old bytes. |
| `T/region_runtime.rs` roots/layouts/streams/undo/concurrency metadata | Page derivable inactive descriptors, versions and root memberships; charge active bindings, locks and pending cleanup to explicit admitted caps. Stream registration/attach/drop must plateau or spill, not accumulate weak keys forever. |
| `T/persist.rs` shared allocator-lock registry and `DurableRegionLog` stream/flush sets; `TxCommitPublisher::publish_object_publications_before_commit_with_markers` | Bound registry keys, dirty target batches and publication result/marker buffers. Prune dead weak keys incrementally; partial flush or lost acknowledgement retains retry/poison state and all unflushed dependencies. |
| Block-region `rebuild_state_from_image`, `block_entries`, `block_metas`, `line_marks` | Fixed-window scan/repair and bounded metadata/free-extent caches or an enforced region-capacity reservation measured at open/growth. If using the latter first, total bound is explicitly a function of admitted region capacity, not falsely independent of it; object-count tests must include this term. |
| Linear memory, engine/module types, live host roots and volatile heap | Explicit capacity/pin budgets, including descriptor/granule arrays and bounded range fill/rollback. Large application live state may be refused, never relabeled as evictable directory cache. |
| Scratch/workspace and old-state destruction | Retire via a bounded cleanup queue; `Workspace::Drop::remove_dir_all`, huge map drops and recursive `Arc` graph teardown cannot run in one charged step. Reserve queue capacity before replacement; recovery can enumerate/adopt stale files without a resident pathname vector. |
| Legacy DGC/object winner APIs and resident in-memory backend | Convert to the indexed path or enforce explicit compatibility input/output limits before allocations. Authoritative in-memory payload counts toward live-state admission; no persistent-cache claim hides it. |

## Reservations, progress, and failure behavior

Publish all configured capacities and maxima with measurements. Reserve at
owners rather than installing a global allocator tracker or unsafe allocation
interception. Use preallocated fixed cells/pages where allocator node overhead
cannot be bounded locally. Checked arithmetic, `try_reserve` and explicit quotas
must precede growth; arbitrary unchecked `clone`/`collect` escapes are prohibited.

Let `S` be resident slot/index cells, `H` source/record cells and leased-view
metadata, `O` mutable overlay/floor caches plus their freeze buffer, `R` all
recovery workers/merge/I/O scratch, `G` collector/builders and adapters at their
actual phase overlap, `P` admitted active/payload/MVCC/alias/type pins, and `A`
declared storage/engine/linear capacity metadata. Require the peak sum, including
old/new states and cleanup, to fit the configured total; per-store reservations
are suballocations, not independent unlimited instances. Disk quota `D` includes
scratch, pinned old generations, merge outputs and orphan cleanup debt. Main-log
publication/retirement reserve is independent of scratch space.

Access budgets include a declared bounded transition allowance for one metadata
descent/range operation. Large validation, cache scanning, spill split/merge,
old-state release and disk cleanup expose cursors. Logical work counters cannot
hide arbitrary device reads or callbacks; emit actual bytes/pages/probes too.

Distinguish `NeedMaintenance { reason, progress }`, admitted-pin exhaustion,
scratch/full storage, malformed authority and transient I/O. A cache miss may
evict up to its work allowance then yield or return capacity pressure; it cannot
scan indefinitely. Reserve output/source/overlay/floor and cleanup space before
returning a reservation or admitting a commit. After LP, install the already
reserved authoritative descriptor even if optional cache insertion is skipped.
Lost acknowledgement poisons the attempted mutation until exact rediscovery;
do not retry with a reused token or fall back to an older root. Failed cleanup
retains dependencies and visible quota debt. Fair maintenance plus bounded pins
and sufficient reserve are progress assumptions; pinned exhaustion need not make
progress and must be reported rather than evicting required state.

## First coherent patch and completion sequence

Do not start implementation until its corresponding formal gate below passes
and the parent authorizes the coherent increment after M2 qualification. A
proposed division is:

1. **First coherent default-and-MVCC patch, gated by A:** introduce metadata/record guards,
   owner budgets, source-pin interlock, stable binding/type separation and bounded
   reusable persistent cells. Migrate all 46 resident-slot dependencies and their
   fallible callers together. Wire default reads, MVCC visible-version fallback
   and rebase, active permission/promotion cleanup, startup transient validation
   and collector edge reads. Enable real clean eviction with tiny-cache churn
   tests; remove startup all-winner installation only after these paths work.
   Preserve existing log/version semantics in this patch; burned values may
   remain in the existing volatile maps under an enforced metadata admission cap
   until the spill patch. Crash discards them; this patch neither adds reservation
   durability nor assumes they recover. This is a coherent testable increment,
   explicitly not full M3.
2. **Separately gated by B:** add bounded external overlay/tail/floor/root indexes, atomic prepared updates,
   durable reservation blocks and versioned checkpoint extension after its
   protocol gate. Exercise absent/burned IDs and abort/root-key churn beyond RAM
   capacity, including restart, consolidation failures and exact-head recovery.
3. Convert full recovery producers **and consumers**, metadata owners and teardown
   listed above; integrate aggregate budgets and pressure scheduling. Retire or
   explicitly capacity-limit compatibility APIs before enabling scalable mode.
4. Qualify full M3 with fixed budgets and growing heap/history on both runtime
   configurations. No completion claim until every owner and failure path is
   included; partial eviction or idle-reopen success does not close the milestone.

## Recommended disjoint ownership after gate A

Agree the owned metadata/guard/budget signatures and default/MVCC visibility
boundary before dispatch. Workers implement those interfaces without editing
shared callsites. The coordinator alone wires modules, fields and shared trait
changes, so independent file ownership does not fragment the authority protocol.
This is a proposed future assignment, not permission to start runtime work now.

| Owner | Exclusive implementation files | Concrete first-patch deliverable |
| --- | --- | --- |
| ObjectHeap/record worker | Existing `T/object_heap.rs` and any newly assigned `T/object_heap/` tests | Range-backed immutable record views, preflight/charged decode, bounded generation-checked handle cells and release. No object-table/cache/admission edits. |
| Cache worker | New `T/object_table/cache.rs` and `T/object_table/cache/tests.rs` | Fixed-capacity cell/index/clock implementation, metadata/source guard ownership, inspected/released-work limits and pressure results. No authority lookup or logical free. |
| Owned-metadata/access worker | Existing `T/object_directory.rs`; new `T/object_table/access.rs` and its separately named tests | `ObjectMetadata`, `RecordRead`, centralized `object_metadata`/`acquire_record`, raw descriptor selection, bindings/type owner interfaces. Hand the coordinator exact raw-directory trait and module-wiring requirements; do not edit its files. |
| Source-lease worker | New `T/region_runtime/source_leases.rs` and its tests | Fixed-capacity exact generation/span registry, RAII read/source guards, retiring-target state and unresolved-error tokens. Hand off `gc_state` field/API changes and all physical-transition consumers to the coordinator; no parallel edits to `region_runtime.rs`. |
| MVCC/visibility worker | Existing `T/mvcc/domains.rs`, `T/mvcc/version_chain.rs`, `T/mvcc/gc.rs`, `T/visibility.rs`, plus assigned MVCC tests | Guarded visible versions and fallback, charged pending/predecessor payload ownership, bounded prune and barrier-rebase cursors. Shared default/MVCC interface must not return uncharged payload clones. No edits to `state.rs` or table/runtime wrappers. |
| Coordinator/integration | Existing `T/object_table.rs`, `T/region_runtime.rs`, `T/state.rs`, `T/promotion.rs`, `T/object_gc.rs`, `T/mod.rs`, `store.rs`, `store/gc.rs`; directory/recovery wrappers and physical-transition callers as needed | One authoritative access facade for all 46 resident-slot expressions and their error-propagating callers; bounded binding/type storage and raw trait implementations; `gc_state` admission/lease wiring; startup transient validation, real eviction, collector/copy/rebase/recovery integration. Keep radix format/core frozen. |
| Qualification worker, if separate | Only new, explicitly assigned access/eviction integration test files | Both-config tiny-cache alias/type/permission/MVCC/abort tests, stale-handle rejection, held-source physical-retire/reuse regression, cap/pressure/error injection and owner counters. Coordinator adds imports/module declarations and runs integrated suites. |

The source-lease worker owns the registry algorithm; only the coordinator edits
`GcCoordinationState` and `ensure_quiescent_cleaner_admission`. The cache worker
owns derived storage; only the access worker defines lookup/guard semantics,
and the coordinator migrates existing `ObjectTable` methods. Heap guards and
MVCC values use that one shared guard representation rather than parallel
source-pin schemes. Existing inline tests stay with their file owner. Any
unexpected shared-file need is handed to its owner as a concrete diff request,
not silently edited by a second worker.

Integration order is shared type/API review, lease and heap/cache primitives,
owned-access facade plus MVCC adapters, then the complete caller migration and
startup/eviction switch. Land the first increment only as a coherent default
and MVCC change after its focused and full tests. Do not land a startup-loop
deletion, a cache that cannot evict, or lease registration without guarded
physical transitions as an independently enabled partial behavior.

## Separate formal gates required before code

**Gate A: initial cache and lease protocol.** Carver owns the new
`tests/transaction_gc_tla/bounded_metadata/` model work; this sidecar does not
create or modify that folder. Keep its evidence separate from frozen M2 checks.
Model two stores, existing committed base plus protected tail, shared sources
across generations, reusable cache cells, VM aliases/type bindings, read/source
permits, active/suspended transactions, promotion and MVCC snapshots/versions.
Include capped existing overlay/reservation maps and process-local burned floors
for absent IDs. Check abort/rebase/evict/reload, permission and snapshot release,
retirement/reuse, capacity refusal, uncertain existing publication, crash and
recovery. Recovery uses existing durable authority only and clears volatile
maps; an abandoned process token or pin is not revived. A host idle alias pins
identity/type only, while an actual read guard pins its exact source. Scratch
indexes remain derived views, never new commit or retirement authority.

**Gate B: durable reservations and external metadata spill.** Extend the accepted
A model before implementing reservation records, floor checkpoints/cuts and
external overlay/floor root switches. Add reservation flush/fence/ack loss,
staged/published scratch roots, scratch loss/rebuild, consolidation/drain,
floor-checkpoint LP, journal retirement and restart. Model bounded RAM, scratch,
main-log reserve and cleanup capacity together. In this phase a durable reserved
upper bound survives crash, while scratch and unused process tokens do not.
Recovery reconstructs floors from checkpoint plus retained reservation records;
a scratch index cannot supply missing durable evidence. The stronger restart
invariants and their negative controls are B requirements, not facts assumed
by A. Full M3 requires both gates and runtime qualification of the later phases.

Required invariants and named negative controls:

| Invariant | Negative control must expose |
| --- | --- |
| Eviction preserves existence, aliases, type and all logical versions | `ResidentMissIsAbsent`, `EvictDropsTypeBinding`, `EvictRebindsAlias` |
| Every successful source read owns the exact live generation lease | `PinAfterRetireCheck`, `ReuseWithReader`, `CacheDropReleasesOtherReaders` |
| Overlay/tombstone wins before base source access; missing authority is error | `BaseReadBeforeOverlay`, `ScratchLossMeansEmpty`, `LookupErrorMeansDead` |
| A: process-epoch floors/frontiers never decrease through eviction, abort or rebase; existing committed recovery authority is preserved | `EvictBurnedFloor`, `RebaseDropsAbsentFloor`, `LiveMaxIsFrontier`, `RecoverUnrecordedVolatileFloor` |
| B: durable reservation floors survive restart; no token within a durably burned block is reissued | `CrashBeforeReservationDurable`, `AckLossReusesToken`, `CheckpointDropsBurnedFloor` |
| Snapshot reads keep visible predecessor and unpublished versions stay invisible | `EvictUsesCurrentForSnapshot`, `PrunePinnedPredecessor`, `PrepareMakesVisible` |
| Old source retirement follows complete new authority and all lease releases | `RetireOnCacheMiss`, `UnpublishedSpillGrantsAuthority`, `PartialTraversalGrantsCoverage` |
| Every admitted transition fits aggregate RAM/disk/reserve limits | `CommitBeforeOverlayReserve`, `UnchargedPayloadClone`, `IgnoreOldNewOverlap` |
| Failed-before-LP retry preserves newer runtime values and uncertain LP resolves exactly | `RestoreOldBaseOnFailure`, `RetryUnknownCommitAsNew` |

Check safety through crashes at each edge, plus conditional progress under fair
maintenance, released pins, available durable reserve and successful I/O. A
permanent snapshot or failed storage is an explicit blocked environment, not a
proof of unconditional liveness. Include one hot object's long history as well
as many sparse one-version objects. Record models/config hashes, commands,
expected failures and independently matched outcomes before implementation.

## Qualification evidence for full M3

Run deterministic default and `transaction-mvcc` tests with tiny fixed caches and
an ordered eager oracle only on bounded test heaps. Required cases include:

* Reopen 10x/100x more objects/history with unchanged admitted working set; no
  all-winner install loop, bounded owner capacities and measured peak overlap.
* Repeated load/evict/reload beyond cache capacity; dense/sparse IDs, aliases,
  custom type overrides, bridge promotion/rollback and reused internal handles.
  A stale record handle must fail, while the stable VM alias remains correct.
* Hot and broad updates/deletions/aborts/root-key churn beyond overlay capacity;
  process-epoch burned versions survive eviction/rebase in A, and the separately
  introduced durable floors for never-committed IDs survive spill/restart in B.
* Active/suspended workspace, host alias, old read guard and MVCC predecessor
  held while current backing moves; physical retire/reuse is blocked until the
  exact required leases disappear. Exercise both concurrent stores and all
  configured MVCC version domains.
* Missing/corrupt base/tail/spill/schema, oversized lengths before allocation,
  scratch loss/full, pin/binding exhaustion and lost acknowledgements at every
  new durable edge. No false absence or rollback of a committed authority.
* Full replay, merge, undo, edge validation, root/frontier capture and teardown
  per-step work limits; one giant transaction/hot chain/root set and many streams
  must not hide an unbounded inner loop. Test multi-region aggregate budgets.
* Real file-backed and supported DAX source paths: reopen after physical source
  retirement/reuse, preserving versions, type/alias identity and coverage proofs.
  Report backend/config limits explicitly and keep unsupported cases open.

Emit reservations, capacities, pins by reason, allocation/release counts,
cache cells/holes, mapping virtual/resident bytes, external-index bytes/read work,
spill/merge passes, cleanup debt and maximum actual work per call. RSS alone is
insufficient. Compare against the resource/write ledger, including reservation
journal/checkpoint write and replay costs; this proposal claims no measured
performance improvement and does not close milestones 2, 3, or later work.
