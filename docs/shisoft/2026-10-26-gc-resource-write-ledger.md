# Persistent GC resource and persistent-write ledger

Date: 2026-10-26. Status: inspected-code audit and implementation map; proposed
contracts below are **not implemented or measured results**.

## Scope and evidence boundary

This sidecar owns only this document. Runtime, Cargo files, staging, commits,
and upstream interactions are outside its scope. Read `AGENTS.md` and the
[Bytecode Alliance AI Tool Use Policy](https://github.com/bytecodealliance/governance/blob/main/AI_TOOL_POLICY.md).
Human review is required before upstream submission.

Inspected worktree: `/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/persistent-gc`.
HEAD at inspection: `cf7cb4c83d73cc1b9a76b108ad6498144b297bf9`.
At entry, `git status --short` listed only the untracked completion plan.
The parent owns baseline preservation and milestone 2; this audit supplies
milestone 1/6 accounting and milestone 3 implementation dependencies. Read-only
workers independently inspected physical writes and slot dependencies. No
runtime tests or Cargo commands were run for this document.

Paths below are relative to `crates/wasmtime/src/runtime/` unless explicitly
qualified. `T` means `transaction/`; `M` means
`vm/memory/tmemory/`; `B` means `M/block_region.rs`. Line numbers identify the
inspected revision, and function names remain the anchors if parallel work moves
lines. Classifications describe application addresses, **not media behavior**.

Important starting facts:

* Immutable GC page payloads append, but their allocator, tail, log-entry-count,
  final-LP, and retirement dependencies overwrite previously addressed metadata.
* The allocator's `block_entries` and `line_marks` are resident state, not a
  second durable bitmap. `BlockMeta` is the durable allocation/reuse authority.
* External object recovery avoids a full object-winner vector **when a directory
  checkpoint is present**. Stream discovery, legacy/nonobject outputs, layouts,
  runtime overlays, and startup object slots have independent growth limits.
* Sparse slots avoid allocating the gap up to a large ID. They do not bound the
  number of resident materialized objects or explicit tombstones.

## Measurement contract for milestones 1 and 6

Instrument both semantic operations and the lowest persistent-write boundary.
`RecordingBackendEvent` (`T/persist.rs:2683`) records operation ordering but
cannot account for allocator writes hidden below the sink. Add a fixed-capacity
or streaming event sink at `B`'s persistent `write`, `flush`, `fence`, image
initialization/growth, and the file/scratch operations listed below. An unbounded
event `Vec` would invalidate the memory experiment.

Each event needs: monotone event and batch IDs, region/incarnation, backend,
thread/stream, operation class from the ledger, offset, requested length,
generation where applicable, publication dependency ID, success/error, and
whether a fault happened before the operation or after completion with a lost
acknowledgement. Record allocation failures and retry bytes too. Record no
payload contents. Instrument a mapped source at acquisition/release separately
from bytes read; an `Arc` keeps a whole mapping alive.

Required output for each identical seeded baseline/candidate workload:

| Measure | Definition / acceptance oracle |
| --- | --- |
| Application write bytes | Sum successful `write` lengths, by ledger class; separately report attempted bytes and uncertain outcomes. Include metadata, framing and CRC, not only object/GC payload bytes. |
| Rewrites and locality | For each region and class report interval overlap with earlier writes, unique bytes, and repeated bytes. Also report exact adjacent transitions (`next.offset == previous.end`), forward gaps, backward transitions, and distance histogram in global event order and per stream. Reuse after retirement gets a separate generation label; it is not a never-written append. |
| Flush work | Requested ranges/count; union and overlap within each dependency batch; actual page-aligned msync ranges or cache-line coverage; fence/sync count and elapsed time separately. A flush covering old bytes is not a new application `write` of all those bytes. |
| Durability graph | Every published reference resolves to a prior completed durable dependency. Recovery after every injected boundary chooses a complete old/new authority; no missing dependency is interpreted as death. |
| Read/replay cost | Mapped read bytes/calls, page reads, cache hits/misses, replay entries, scanned physical blocks, sort spill/merge bytes, passes, scratch high-water and file count. Count retries and repeated validation. |
| Memory | Current/peak allocations by owner including capacities, BTree nodes, record holes, decoding copies, simultaneous old/new states, per-worker buffers, mapped virtual bytes and resident mapping pages separately. Report pin reason/count/bytes and evictable bytes independently. |
| Reclamation | Required live bytes, obsolete bytes by protecting dependency, retired bytes, reusable bytes, exhausted-generation bytes, reserve high-water and copy/reclaim ratio per cycle. |
| Per-call work | Actual block probes, entries decoded, source-validation bytes, merge records, slot reconciliations, releases and destructor work. A loop draining many bounded steps in one API call is not a bounded API call. |

Application counters must reconcile against the backend trace by class with zero
unclassified writes. Device/filesystem traces, if collected, are a different
measurement: neither appending at a logical offset nor using `MS_SYNC` proves
sequential media I/O. This audit establishes no throughput, latency, RSS, device
write amplification, or performance improvement claim.

## Persistent-write inventory

The inventory includes steady state, creation/growth, recovery repair, failure
cleanup, and auxiliary files. `S-local` means increasing within an allocated
extent; `R` means overwrite of an existing address or allocator-selected extent;
`init` means creation-only contiguous ranges. All proposed append replacements
require a format/version and recovery contract; none is a drop-in deletion of a
flush.

`D/F` anchors below mean DAX/file-backed implementations respectively in `B`.
Both delegate physical stores to `FileBackedMapping::write:296` (`copy_from_slice`
at :306); DAX changes persistence operations, not the write taxonomy.

| ID / path and actual function anchors | Application access | Durability dependency and reconstructible state | Instrumentation hook and proposed append replacement |
| --- | --- | --- | --- |
| W01 object, root, memory-size, undo and legacy-GC data: `T/persist.rs::encode_data_record:54`, `encode_undo_data_record:324`, `TxCommitPublisher::publish_tmemory_undo_before_in_place_write:2514`, `publish_object_publication_before_commit:2555`, batch :2591; `B::append_data_record` D/F :3809/:5446, payload :3869/:5506 | S-local within current chunk; R across newly allocated/reused extents and streams. Payload includes type-specific header/framing/CRC. | Publication points into durable data; undo data+log must precede in-place mutation. Uncommitted object append is not a winner. Authoritative live payload cannot be reconstructed from allocator state; winners can be derived from committed log/directory. | Tag domain/record bytes at encoder/sink and physical mapping. Keep append; coalesce bounded batches and stop encoding entire giant records when range API available. Do not double-log already-authoritative facts. Retire only with exact covered authority. |
| W02 PGC/context/mark/directory/cut page appends: `T/persist/gc_pages.rs::TxGcPageStore::append:158`, `append_gc_record_ref_impl:240`; `T/durable_gc/context.rs::ContextBuilder::append:229`; `T/durable_gc/paged.rs` flush | S-local payload, same allocator/tail R dependencies as W01. `append_page` creates no log entry. | Unpublished pages have no authority. On `publish`, all staged dependencies across regions are flushed before manifest log publication. New COW root may reference old shared pages; do not retire them by age alone. | Emit page tag, epoch/sequence, staged/published and physical record ref. Parent M2: keyed immutable leaves/path appends with unchanged-page reuse; batch dependency flushes. Reconstruct dirty inputs from committed publications/relocations/completed liveness where possible. |
| W03 main-log entries and GC manifests/relocation decisions: `B::append_log_entry` D/F :3892/:5529; entry stores :3943/:5580; `T/persist.rs::TxDurableLog::append_gc_record:903`; `T/persist/gc_pages.rs:288` | S-local entries; interleaved streams/allocator reuse not globally contiguous. | Entry data refs must already be durable. GC manifests use a final committed entry directly, after dependency flush. Relocation decision publishes same-version redirect; raw copy alone cannot replace origin LP or ordinary version conflict checks. | Tag entry role, txid, data refs and commit bit. Keep append; new explicit transaction commit record could replace W07 only with scanner/CRC/grouping format change. Bound publication batch bytes and replay interval. |
| W04 durable allocation and generation: `B::alloc_chunk_for_kind` D/F :3689/:5280; per-block `write_block_meta` :3731/:5322, range flush+fence :3733/:5324; sinks :4767/:5770. `M/durable_log.rs::BlockMeta:62` is 32 bytes | R into durable block table, one entry per extent block; entries in a run adjacent. | Durable non-free metadata flush/fence occurs before new log/data header. `reusable_chunk_generation` prevents unsafe reuse/exhaustion. Heap `BlockEntry.used/list_num` changes are volatile, not durable writes. Metadata is authoritative now; can only reconstruct safely from a new allocation/retirement authority plus checkpoint. | Tag allocation range/kind/old+new generation; fault between individual meta stores and header initialization. Append extent allocation records with checkpointed free/generation index; reserve journal space independently of allocator being journaled. Preserve exhausted-generation exclusion. |
| W05 new extent headers: `B::alloc_log_block` D/F :4008/:5336 (header :4019/:5347); `alloc_data_chunk_for_class` :4040/:6141 (header :4066/:6167); header sinks :4191/:6302 and :4195/:6306 | Init at allocator-selected R location, not global EOF. | Allocation metadata must survive before extent is usable; header and data become durable before log refs. Header stream/sequence/generation/extent validate replay. Reusing an extent can leave old bytes around a partially installed new header. | Trace full encoded header writes and partial-store fault points. Append self-describing immutable extent prologue with allocation-journal binding; derive cursors from validated prologues/commit tails. Do not assume aligned header store is atomic. |
| W06 rollover links: `B::append_data_record` D/F previous-header stores :3833/:5470; `append_log_entry` previous-header :3913/:5550 | R backward to previous chunk/log header (`next_chunk`/`next_block`). | Next extent must be valid before following link; recovery/discovery already scans physical headers/sequence, so links are reconstructible as an index. Current flush tracking must still account for overwritten old header. | Tag old/new extent and register both changed ranges, including rollover source. Remove durable links in a versioned scan/index-based format or append link records; reuse existing header/sequence discovery rather than duplicate journal if adequate. Verify torn links and flush coverage. |
| W07 current data tails/log counts: `B::append_data_record` D/F full header tail stores :3874/:5511; `append_log_entry` full header count :3948/:5585 | R repeatedly to same data/log header after each S-local append. | Readers bound data by `tail_block_delta/tail_in_block` and logs by `entry_count`; removing these now exposes stale/uninitialized bytes. Current stream map is reconstructible from headers, but these durable boundaries are not redundant without replacement framing. | Separate payload vs tail/count bytes; count repeated header/cache-line/page coverage. Append sealed batch/extent trailers or commit records with length/count/checksum and generation; reconstruct active tail from bounded scan/checkpoint, distinguish staged GC pages from publications. |
| W08 application final LP: `B::mark_last_log_entry_committed` D/F :3954/:5591, full 32-byte entry rewrite :4004/:5641; `T/persist.rs::publish_commit_lp_deferred_retirement:2662` | R to last existing entry; changes commit metadata and CRC, writes full encoded entry. | Flush log+fence is the application durability boundary. Undo retirement is later. Recovery requires final LP to accept the grouped transaction. Error/lost ack may mean committed. | Distinguish first append and LP rewrite; inject torn CRC/partial store, pre-flush, post-flush, post-fence/lost ack. Append separate immutable commit record covering exact transaction/streams/dependencies; format/version scanner/model change required. |
| W09 type layout metadata: `B::append_type_layout_metadata` D/F :4216/:5709, whole-block write/flush/fence :4235/:5722; sinks `write_type_layout_metadata_block` :4972/:6257; `T/persist.rs::ensure_type_layout` | R to fixed metadata area, even when adding a layout logically. | Layout must be durable before any object requiring it becomes visible; `TypeLayoutRegistry` is needed to decode/trace. Current metadata block is authoritative and capacity-limited; do not infer schema from objects. | Record layout ID, encoded addition bytes versus whole rewritten bytes; trace existing-layout no-op separately. Append immutable layout records in main-log storage, checkpoint ID/fingerprint index with object-root dependencies; eliminate whole-block rewrite and retain compatibility/migration policy. |
| W10 raw GC copy reserve/increments/finalize: `M/block_region/gc_copy.rs::gc_reserve_copy_extent:45` header flush/fence :90; `gc_write_copy_extent:132` write/flush/fence :152; `gc_finish_copy_extent:157` header/tail write/flush/fence :170. Macro covers both backends. | Copy bytes S-local in reserved extent; R initial/final header and allocation table. Controller increments <=2048 bytes; low-level write API permits <=4096 bytes. | Copy increments durable before final tail; final source checks + committed relocation precede directory refresh/cache release/source retirement. Initial extent is not a committed live object. | Tag copy ID/source/destination generations, per-increment flush and bytes reread/CRC. Batch several increments under byte/work reserve then flush once before relocation; append immutable extent completion descriptor instead of tail rewrite. Persist progress only when needed to bound restart work. |
| W11 retirement: `B::PersistentGcRegion::retire_chunk_for_gc:1911`, per-block `Retired` metadata :1949, flush :1951; fenced callers `gc_retire_generation:1903`, undo :1973/:1991, whole-dead-object :2091 | R into block table; does not erase old payload. Volatile allocator entry is released too. | Exact live/source/metadata/cut closure and cache/source pins must be resolved before retirement; generation must match. Reuse occurs only after durable retirement and new generation. `gc_retire_generation` conservatively retains current tails and extents >16 blocks. | Tag retention reason/proof authority and every block retired; fault midway through run, before fence, after fence/lost ack and before reuse. Append generation-bound extent retire records; checkpoint free index. Make retirement replay idempotent; reserve space for retirement itself. |
| W12 reopen/refresh orphan repair: `B::rebuild_state_from_image` D/F :4570/:5973, uncovered Active/Sealed → Free :4683/:6066; range flush+fence :4704/:6087 | R on open and refresh; Free resets generation/extent fields. | Repairs allocation reservations not covered by recognized headers. Existing code decides from physical metadata/header scan, not an allocation journal. Must not free valid referenced data or permit stale address reuse. | Trace repair cause/generation, not just user commits; partial repair faults and refresh retry. Derive orphan status from committed allocation/batch authority and append abort/free decisions, preserving high-water generations. Validate interaction with surviving old headers in reused extents. |
| W13 bootstrap/superblock/descriptors: `B::initialize_region_image` D/F :4474/:5872; header :4481/:5880; initial Free and reserved metadata entries :4486/:5885 and :4489/:5888; `write_metadata_desc_table` :4964/:6249, layout initialization :4495/:5900; reserved-range flush/fence :4496/:5901 | Init contiguous metadata but duplicate writes Free → reserved Active. Header location fixed. | Storage incarnation/format, block table, metadata descriptors and layout root establish all address meaning. No separate atomic bootstrap publication currently wraps the multi-write operation. | Include metadata init and direct `write_region_header` mapping store :4827/:5931 (bypasses region `write`). Use immutable bootstrap + append versioned checkpoint/root records with recoverable discovery; explicitly account bounded initial anchor writes if unavoidable. Tear/reopen every creation phase. |
| W14 region/file growth: `B::grow_to_blocks` D/F :4279/:5805; new Free metas :4313/:5839; header :4324/:5850; meta/header flush/fence :4328/:5854. DAX `grow_linear_payload_to_blocks:4338` rewrites all payload extent metas :4436 and header :4446 | Init appended metadata entries + R existing region header/extent descriptors; file size metadata changes. | Mapping/file length must support referenced ranges. DAX linear growth refuses metadata table relocation; growth within that scope still rewrites prior payload block descriptors. Rollback after mmap failure changes file length again. | Tag old/new sizes, rewritten versus new block metadata, rollback. Append growth/extent-extension records and checkpoint capacity; do not publish increased range before backing exists. Need crash contract covering file length/header disagreement. |
| W15 filesystem creation/resize: `B::new_file_backed_mapping:789`, `_in_window:805`; `finish_file_backed_mapping:940`, `_in_window:981`; `FileBackedMapping::remap_len:339` | File create/truncate/`set_len`; filesystem metadata, outside S/R byte-store metric. | Remap growth syncs file metadata (`fence_all`/`sync_all`); mapping error attempts size restoration. Extent/backing identity must match bootstrap. | Emit create/truncate/set-length/remap/rollback/sync events. Preallocate bounded segments or append new immutable segment files + manifest where allowed; cannot classify filesystem metadata as sequential media writes. Preserve existing-file collision/creation semantics. |
| W16 direct linear-memory publish and rollback: `vm/memory/tmemory.rs::commit_staged_tmemory_granule:318`, `_within_capacity_for_mvcc:380`, `apply_recovered_tmemory_undo_rollbacks:403`; DAX `commit_range:1055`, capacity :1074; file :1372/:1394; `M/linear_region.rs::MappedLinearRegion::write:731` | R to application-selected granules; multi-region write splits ranges. Undo replay is also a persistent overwrite. | Undo data+undo log flush/fence precedes dirty bytes. DAX/file commit_range writes, flushes, fences; final transaction LP follows durable updates. Rollback restores loose-end bytes before normal admission. | Tag granule/undo/version and write/flush per segment; include abort/reopen/growth zeros/copies. Append redo/COW granule pages + persistent mapping/root if zero R writes is a global requirement; this requires transaction/memory semantics and recovery changes, not just GC refactoring. |
| W17 module sidecar: `T/reopen.rs::CheckedModule::create_manifest:140` | Sequential file create/write magic+Wasm then file `sync_all` and parent-dir `sync_all` :149/:154. | Exact module manifest/namespace must exist for checked reopen; `verify_manifest` reads whole file. It is auxiliary durable data, not the GC sidecar document. | Record creation/file bytes/syncs and failures. Already immutable create-new; avoid rewriting unless module lifecycle explicitly changes. Bound or stream module read/verification independently of slot cache. |
| W18 recovery scratch: `M/recovery/external_index.rs::Workspace::new/create/Drop:30,48,59`, builder spill :197; `external_records.rs::RecordSorter::spill:66`, `RecordMerge::step_inner:137`; `object_index.rs::ObjectReplayBuilder::finish:88` | Sequential runs/merged index output; seeks for indexed reads; create/rename/remove filesystem metadata. `BufWriter::flush` is not durable `fsync`. | Reconstructible scratch, never durable authority. Durable source pins survive until replacement authority installed. Crash may leave scratch dirs; no recovery authority may depend on scratch surviving a reboot. | Separate scratch from main storage, include spill/merge bytes/temporary peak/file count and cleanup work. Keep bounded sequential spills and two-way merge; replace repeat full rebuild with authoritative paged-directory reads plus bounded tail replay once format permits. |
| W19 persistence operations: `B::FileBackedMapping::flush:310`, `flush_file_backed_mapping:1276` aligned `msync(MS_SYNC)`; `fence_data:325` → `sync_data`, `fence_all:332` → `sync_all`; DAX `PersistEngine::flush:1476` → CLWB, `fence:1486` → SFENCE | Not new application stores; expands/collapses persistence coverage at page/cache-line granularity. | Completion ordering matters for every prior row. File/DAX/research pretend-DAX differ; no-op test/research persistence does not establish real crash safety. | Trace requested and actual aligned ranges/line count, completed fences/syncs and errors. Coalesce ranges only within dependency DAG; preserve fence before published ref/LP/reuse. Use real backend plus deterministic persisted-image emulator. |

There is no additional persistent bitmap/Immix line-mark write hidden behind
W04/W11: vector mutations are memory resources, covered below. `VMemoryBlockRegion`
mirrors data/header/entry operations (`B:2753,2836,2898`) in RAM and has no storage
durability evidence. `InMemoryTxDurableLog` (`T/persist.rs:851`) similarly retains
record vectors; exclude its bytes from real-file performance comparisons.

### Flush and publication order to preserve

* **Object single publish:** data append → `flush_data` → fence → nonfinal log
  append → `flush_log` → fence; final LP rewrite → `flush_log` → fence.
  **Batch publish:** append all data → data flush/fence → append all nonfinal log
  entries → log flush; final LP later supplies log flush/fence. These are distinct
  paths in `T/persist.rs:2555,2591,2662`; do not assume per-object fences in both.
* **Undo:** append old bytes → data flush/fence → undo entry flush/fence →
  in-place linear update flush/fence → final LP flush/fence → later undo
  retirement. `TransactionState::publish_commit_lp` (`T/state.rs:1823`) defers
  cleanup; retirement failure after committed LP must not turn success into an
  abort. Track outstanding cleanup/reservations separately.
* **GC pages:** append staged pages (no main-log entry per page) → append
  manifest body → `flush_gc_dependencies` (all affected regions) → append final
  GC entry → log flush/fence. `T/persist/gc_pages.rs:240` establishes this order;
  generic `TxDurableLog::append_gc_record` also flushes body before its entry.
* **Copy/retire:** durable allocation+initial header → durable copy increments →
  durable tail/final validation → relocation data/decision commit → runtime
  directory+loaded-cache reconciliation → release old source pins → exact
  retirement proof → block-table retire flush/fence → generation-changing reuse.
  Source release and authority publication cannot be swapped.
* **Flush sets:** `DurableRegionLog` (`T/persist.rs:879,2317,2326`) stores pending
  data/log blocks in `BTreeSet`s, flushes entire data prefix from chunk start to
  current tail (`B` D/F :4117/:5645), and entire log block (:4127/:5655).
  Repeated flushes therefore cover old bytes. Both pending sets are removed with
  `mem::take` **before** the flush loop; partial failure tests must establish
  replay/poison/retry behavior rather than assuming the remaining set is queued.
* **Rollover:** previous-link writes and allocator/header writes are hidden
  underneath logical append. Physical trace must verify persistence coverage
  of both source and destination; a pending set containing only the newly
  returned current block is not evidence that the old link was flushed.

Fault injection must model torn stores and incidental persistence of adjacent
dirty data on a page/cache line. Synchronous flush APIs do not make a multi-store
header, block-meta run or LP CRC rewrite atomic.

## Resident allocation and bounded-recovery inventory

Pin categories used here: **required** = active/dirty/visibility-sensitive state
that cannot simply disappear; **evictable** = clean state with a retained
authoritative reload path; **derivable** = reconstructible state whose current
implementation still allocates it eagerly. A mapping is not equivalent to a
heap copy, but both source lifetime and faulted resident pages must be reported.

| Owner and actual location | Growth / present behavior | Pinning and concrete bounded replacement / hook |
| --- | --- | --- |
| `ObjectTableSlots` / `ObjectTable`, `T/object_table.rs:64,155` | Sparse `BTreeMap<usize, Option<Slot>>`; materialized winners and explicit `None` entries; `high_water` is scalar. `live_count` is presently tied to materialization. | Clean persistent metadata is evictable only after splitting authoritative existence from slot residency. Remove evicted map nodes; do not insert tombstones for cache misses. Count resident/tombstone nodes and retained capacity independently of allocation frontier. See slot dependency table below. |
| `ObjectHeap`, `T/object_heap.rs:149` | `records: Vec<Option<ObjectRecord>>` appends handles; discarded records leave holes. `PersistentMapped` retains an `Arc` source plus header/location; volatile records retain payload and heap region. `compact_records` builds a second heap and a remap map. | Dirty/volatile/snapshot records required. Clean mapped records evictable with their slot. Need bounded reusable handle storage with stale-handle protection or stable indirection; a cache that calls `discard_record` alone still grows with load history. Charge handle capacity, holes, payload, source owners, compaction/remap peak. |
| Object aliases and bridges, `T/object_table.rs:158–166` | Forward/reverse transaction-handle maps, reserved handles, retired handle ranges, GC bridge maps, free list. Number of live aliases and fragmentation/history can grow. | Active host/Wasm handles and volatile bridge targets required. Pin identity/alias binding; payload need not stay decoded if all access paths acquire a guard. Keep alias identity when evicting clean metadata. Bound handle admission/range fragmentation; never turn eviction into handle retirement or ID reuse. |
| Host roots and durable reference bindings, `gc/enabled/rooting.rs::RootSet:440`, `T/durable_ref.rs::DurableReferenceRegistry:20`, `store.rs:504` | Root maps/scoped roots, owned-root slab, weak liveness flags, LIFO roots, external-root map; bidirectional durable function/extern identity registries. | Live host roots and external/function identity bindings required; report as application pins. Dead weak roots/registrations need bounded trimming/lifecycle policy. Never persist process addresses or use cache eviction to revoke a live host reference. |
| Root/frontier capture, `store/gc.rs::collect_persistent_transaction_objects:1119`, `T/state.rs::RuntimeGcCapture:188`, `start_paged_gc_capture:5318` | Enumerates host/global/table/element handles into a vector before bounded slices; capture owns its `IntoIter`. Clones recovered `application_frontier` into a resident map before writing frontier pages. Legacy runtime GC additionally owns root vectors. | Snapshot identity must remain stable under exclusive admission, but list storage is derivable. Add cursor-based root/handle enumeration or bounded external snapshot, stream frontier descriptors from a paged stream index; charge the original snapshot/vector capacity while retained. Root pages alone do not bound capture RAM. |
| Type registries, `T/type_layout.rs:85`, `T/object_table.rs:167–172`, `T/region_runtime.rs:348`, `T/reopen.rs:196` | Layout maps and fingerprint buckets; field vectors per struct; per-table Wasmtime/check-module maps and cloned recovered registries. Not bounded by object cache. | Runtime engine type bindings and layouts used by pins required. Other durable layouts can be indexed by ID/fingerprint in a paged source. First migration may retain an explicit layout/module budget; report it rather than charging a whole registry clone as fixed overhead. |
| Runtime directory overlay, `T/region_runtime.rs:339` | `entries`, `removed`, `reservations` are explicitly unbounded; external base alone does not bound the overlay. `DirectoryRebaseDrain` retains old maps/base during switch. `get` prioritizes removed/overlay over base. | Uncommitted reservations required; committed entries/tombstones derivable from base+tail but cannot be dropped without preserving authority. Use byte-capped sorted runs/pages and bounded merge, with exact publication cuts. Reserve memory before mutation. Count current overlay plus drain and old/new base simultaneously. |
| Version/identity metadata, `T/region_runtime.rs:328,663,1020` | `object_versions`, persistent root/version maps, unbound globals; allocation/directory frontiers are scalars. Drain removes only versions covered by committed base and conservatively keeps burned reservations for absent objects. | Burned versions required until covered by a correct replacement authority; eviction must not reuse them. Persist/coalesce an indexed version-reservation frontier or establish a validated global monotone reservation scheme. Do not infer high-water from maximum live object. Charge aborted IDs and root-key churn tests. |
| Stream/cleanup authority, `T/region_runtime.rs:292–320` | Assigned/free/retired/reclaim-on-release stream sets; deferred undo cleanup map of chunk sets; lock authority granule versions and terminal/conflict sets. | Active stream leases/transactions and failed undo cleanup required. Spill completed stream descriptors/cleanup queue and page version state, or enforce explicit concurrency/history limits. Test repeated store attach/drop and retirement failures; report stream and pending-chunk counts, not only active stores. |
| Log adapter and storage registries, `T/persist.rs:111,851,879,1971` | Shared allocator-lock registry holds path/identity keys and weak values; `DurableRegionLog` caches stream cursors plus pending data/log `BTreeSet`s; in-memory backend retains every data/log record. | Dirty flush targets required until persisted/replay resolves; stream cursors derivable only with safe tail/sequence reload. Cap pending batches, prune dead weak-registry keys, page inactive descriptors. In-memory backend is authoritative RAM, not an evictable persistent cache. Count process-wide keys across repeated storage creation. |
| Transaction workspaces, `T/state.rs:421` onward; `T/promotion.rs:4,719` | Staged object/read/write maps/sets, undo, prepared publications, root deltas, promotion vectors/visited set; payload clone/encoding buffers. `TxCommitPublisher::publish_object_publications_before_commit_with_markers`, `T/persist.rs:2601`, retains per-publication pointer and marker vectors. | Active dirty transaction/promotion state required. Separate application transaction budget/backpressure; bounded GC cache cannot cap arbitrary transaction size. Streaming commit must preserve whole-transaction LP semantics, rollback, and the existing reserved visibility/version rules. Count all coexisting encoded and staged copies. |
| MVCC, `T/mvcc/domains.rs:29`, `T/mvcc/version_chain.rs:98` onward | Per-domain prepared maps, retained `VersionChain` deques, `Arc` payloads and commit records; snapshots can retain prior object/memory/table/global versions. | Snapshot-visible versions required. Do not evict a chain based only on current directory winner. Prune at the supported visibility horizon, budget pins separately and reject/backpressure when retained history exceeds its reservation. Run same cache/alias tests with `transaction-mvcc`. |
| MVCC rebase/prune temporaries, `T/mvcc/gc.rs::validate_rebase_state:273`, `prune_versions:75` | Rebase builds `expected_objects` with newest payload clones; prune budget counts chains rather than the number/bytes of versions inside one chain. | Rebase must stream expected state or reserve explicit object/payload bytes; prune must charge versions/bytes as well as chains. One hot object with long snapshot history is a separate adversarial case from many one-version objects. |
| Block region runtime, `B:2533,3461` and file-backed region struct | `block_entries`, `block_metas`, `line_marks` scale with region capacity, not active objects; `streams: BTreeMap` scales with discovered streams. | Derivable allocation/free index, but current fast allocation depends on full vectors. For a whole-runtime bound, page block metadata/free extents and avoid whole-region line arrays for persistent log regions. Until then declare capacity-dependent bytes outside the object cache and include them in total RAM. VMemory additionally owns the full region byte vector. |
| Image rebuild, `B::rebuild_state_from_image` | `covered_blocks = vec![false; num_blocks]`, tail maps per stream, repaired-run vector; image refresh can recreate them during normal shared-storage operations. | Derivable. Stream coverage/repair in fixed windows or externally sort chunk extents and validate coverage; coalesce/flush repair runs incrementally. Keep sequence high-water safe even if current stream tail is retired. Count refresh peaks/repetition, not just first reopen. |
| Ordinary stream discovery, `M/recovery.rs:1659` | `BTreeMap<stream, parts>` with all ordinary log blocks/data chunks; sorting and conversion create vectors. GC/relocation/directory streams retain only their latest discovered part; ordinary application lists do not. | Derivable. External fixed-record `(stream, sequence, block, generation)` index implementing `StreamBlockIndex`; page stream descriptors too. A cursor must resume without materializing all block IDs. Duplicate sequence/gap validation still required. |
| Replay results, `M/recovery.rs:53–183,329–432` | `streams`, application-frontier map, `Vec<StreamReplay>`, final `winners`, classified results/root/size vectors, GC records, undo payloads. Directory mode removes object candidates from nonobject winners, not these outputs. | Derivable except pending rollback dependencies; use persistent/scratch indexes and iterators through consumers, not a final `collect`. Bound per-worker concurrency and shared sorter reservations. Root lists are semantically live data but need not be one resident vector. |
| Legacy pending transaction, `M/recovery.rs:1790` | `PendingTransaction.entries` grows until final LP; undo recovery copies old granule bytes into `RecoveredTMemoryUndoRollback`. Directory replay has committed two-pass object scanning, but its `replay_stream`, `M/recovery/directory_replay.rs:148`, still collects undo entries and rollback payloads. | Required rollback information until applied, but entries/payloads can be replayed from retained sources with bounded ranges. Use final-LP discovery then reread (`CommittedStreamCursor`) for compatibility and an external reverse/version rollback index. Check exact undo ordering before replacing vectors. |
| Legacy relocation/GC, `M/recovery/relocations.rs:26`, `T/durable_gc.rs:298,382,981` | One relocation chain per object/version in compatibility path, DGC1 records, resident mark/pending/update maps, recovery seen-sequence map. Repeated relocation of one version is flattened, different versions still grow. | Derivable from retained logs; directory path joins raw events externally. Explicitly migrate/reject/limit old formats; do not silently call them bounded because new PGC path is paged. |
| External object construction, `M/recovery/directory_replay.rs:99`, `object_index.rs:25,88,381` | 4096 × 256-byte sort event buffer; fixed-record 132-byte current-object scratch index, one current group; two-way merges. Base and every newer publication/relocation still require traversal. `finish` drains merges and validates all current sources synchronously. | Buffers bounded locally, scratch bytes/work scale with input. Scratch `Arc<Workspace>` pins index files, not all object slots. Expose resumable merge/final validation and a shared scratch-byte quota; count object-source validation rereads. Current hardcoded 4096 records must be charged to configured total budget. |
| External nonobject winner index, `M/recovery/external_index.rs:136`, `external_records.rs:33` | Fixed-capacity spill buffers, numeric run names, two readers + writer with 4096-byte I/O buffers. No in-RAM run-name list. `recover_region_with_options`, `M/recovery.rs:390`, still copies final index winners to a vector and classifies them. | Evictable index pages; source records remain pinned until durable replacement. Keep external index through root/layout/tmemory consumers. Count simultaneous object+nonobject sorter buffers and merge/output buffers; a bound per builder is not a bound for all builders/workers. |
| Composite recovery, `M/recovery.rs:833`, `T/persist_region_set.rs:278` | Holds region inputs, composite source segments, vectors/maps and parallel recovery outputs before merging. | Region mappings pinned while used. Enforce global worker/buffer budget across regions; spill merged winners/descriptors. Existing worker cap within a region does not itself cap aggregate multi-region memory. |
| Paged GC and context, `T/durable_gc/paged.rs:34,357`; `context.rs:14,164` | Dirty leaves capped at 2..=1024; index/scratch accounting in `from_cache_bytes`; context builder 4096-byte leaf + bounded fanout/levels, declared `MAX_BUILDER_BYTES = 128 KiB`. Adapter/source buffers are separate. | Dirty pages required until publication/replay; clean pages evictable. Preserve config's fixed reserve and charge simultaneous collector, graph adapter, metadata I/O, builders, and encoded copies. Existing `cache_bound_bytes` is collector-owned metadata only. |
| Directory/cleaner state, `T/state/directory_gc.rs:191,217`; `T/durable_gc/cleaner.rs:105` | Fixed cursors/builders/source-validation state, old/new authority handles, per-call report vectors. Cleaner caps complete record 64 KiB, chunks 16 blocks, copies at most 2048 bytes per increment; controller progress is process-local. | Copy/source pinned until relocation published and all caches released. Charge full validation/read buffers even when copy increments are small. Reports must be budget-capped or streamed. Add generation-bound resumable cleanup state for milestone 5. |
| Legacy/full-graph APIs, `T/object_gc.rs:202,278`; `T/object_table.rs` mark/sweep and recovery-report helpers | Reachable/dead/grey sets, dangling/root-error reports, reachable record locations, copied/retired ID vectors; volatile compaction can hold heap+remap. | Legacy/test oracle can remain explicitly outside scalable API, but callers must be enumerated and limits enforced. Paged collector cannot fall back to full-heap oracle on a routine miss/retry. |
| Linear runtime memory, `M/linear_region.rs:475,695`; `vm/memory/tmemory.rs` storage structs | Per-region/chunk `ChunkList`, dirty-child vector, granule transaction-info arrays; `fill` creates `vec![byte; len]`. User linear payload and granule metadata grow with memory size. | Application live data/active dirty state required; distinguish it from GC RAM. Use bounded fill/read/rollback chunks and account descriptor/granule arrays. Size is an explicit deployment constraint until paged. |

## Milestone 3: slot call dependency map and implementation contract

`ObjectTable::live_slot` (`T/object_table.rs:2856`) returns a borrowed **resident**
slot or error. It does not consult external authority. Independently enumerated
with `rg` and enclosing function names: **46 production call expressions in 41
functions** (40 expressions / 35 functions in `object_table.rs`, two each in
`promotion.rs`, `state.rs`, `object_gc.rs`). Definition and test-only helpers
`current_record_handle_for_test:3555`,
`current_record_is_persistent_mapped_for_test:3675`, and test modules/calls are
excluded. No direct production call occurs in store, heap, type-layout or MVCC
files; their dependency is through table/state APIs. Call counts are a migration
check, not a correctness proof.

All paths in the following table are under `T/`. An unqualified function is in
`object_table.rs`.

| Function and call line(s) | Concrete dependency / required migration |
| --- | --- |
| `refresh_persistent_object_from_shared_directory:1197` | Resident comparison first, then authoritative load. Use as load/refresh seam with admission, source pinning and error/absence separation; a clean miss is normal. |
| `associate_live_gc_ref_for_transaction_bridge:1281` | Bridge target must exist; keep bridge identity outside evictable slot and pin volatile target. |
| `transaction_ref_handle_for_object_id_avoiding:1368` | Already refreshes before checking slot; refresh must acquire reservation and preserve one stable handle/ID association. |
| `associate_transaction_ref_handle_for_object_id:1392` | Validate authoritative identity without permanently retaining payload. |
| `object_id_for_transaction_ref_handle:1432` | An alias must resolve after metadata eviction; cache miss is not dead handle. |
| `known_object_id_for_transaction_ref_handle:1459` | Current `Option` path discards error; add fallible authoritative resolution or keep explicitly resident-only semantics with a separate caller path. |
| `live_bridge_gc_ref_lookup_for_object_id:1537` | Preserve GC bridge binding independent of cache; active volatile bridge state required. |
| `persistent_ref_abi_for_object_id:1554` | Persistent classification/ABI comes from authority, not materialization. |
| `live_bridge_ref_abi_for_object_id:1578` | ABI choice must preserve alias/bridge identity across eviction. |
| `persistent_object_id_for_raw_ref:1596` | Current failed slot lookup returns no object. Resolve persisted raw identity through metadata; propagate I/O/corruption instead of invalidating a valid raw ref. |
| `contains_persistent_object:1623` | Current boolean resident test. Split `is_resident` from fallible `persistent_exists`; migrate callers that need existence. |
| `next_gc_visit_candidate:1750` | Traversal epochs currently stored in slots. Persistent visit state must be external/budgeted; pinning every visited persistent slot for a whole traversal defeats a fixed cache. Resident volatile bridge marks remain required. |
| `reconcile_directory_slots_step:1817` | Deliberately resident-only reconciliation under quiescence. Do not load an absent cache entry merely to reconcile it. |
| `discard_obsolete_directory_records_step:1876` | Compare resident current handle and active read/source pins before release; unloaded authority is not a dangling record. |
| `discard_obsolete_chunk_records_step:1983` | Same source lease rule for a retiring chunk; preserve pinned old views across refresh. |
| `kind:2002` | Return metadata from volatile/pending state or authoritative directory. |
| `runtime_type_index:2009` | Preserve process type binding outside evictable slot or deterministically reconstruct it from checked module/schema. |
| `set_runtime_type_index:2018` | Mutation of binding must survive eviction. Installation currently uses previous slot type fallback (`:2545`); removing slot would erase it. |
| `version:2027` | Preserve logical version, directory version and physical source generation as separate identities; authoritative metadata read where appropriate. |
| `is_persistent:2036` | Confirm unloaded object's persistence from authority; do not error solely on cache miss. |
| `payload:2040` | Guarded demand read; account full decoded payload separately or use bounded field/range API. |
| `install_current_payload_snapshot:2067` | Preserve prohibition on mutating shared persistent current state by snapshot installation. Pin through operation. |
| `trace_persistent_slot:2081,2106` | Guard one source/range; classify child via metadata without loading child record. Keep error versus dangling/nonpersistent distinction. |
| `trace_runtime_slot:2121` | Resident volatile source or guarded persistent source; slot visit-state lifetime explicit. |
| `trace_object_ids:2131` | Source must be acquired; returned `Vec` still grows with references. Scalable callers need cursor/one-edge API. |
| `update_payload:2245,2250,2251,2252,2253` | Five reads of kind/layout/type/persistence/workspace flag. Acquire one stable pinned metadata/record guard, then reserve replacement before mutation. |
| `granule_id:2281` | Preserve persistent vs workspace-shared/volatile concurrency identity, including same ID used by shared authority. |
| `object_pending_publication:2303` | Pin source while encoding; budget publication staging. |
| `persistent_object_pending_publication_from_payload_with_record_version_inner:2385` | Required metadata and in-place promotion overlay must remain stable through version reservation and encoding. |
| `persistent_gc_copy_publication_with_record_version:2430` | Acquire source/pin and validate expected version; no accidental new logical version during physical copy. |
| `committed_mapped_persistent_publication_entry:2631` | Pin metadata while constructing committed directory entry; commit can change authority even if cache admission later fails. |
| `install_persistent_gc_copied_publication:2732` | Atomic authority/cache replacement with old-view source leases; release only unreferenced backing. |
| `validate_persistent_payload_refs_with_pending:2824` | Validate child via committed metadata plus pending promotions; current `let Ok(...) else` must not turn unloaded child into missing/volatile. |
| `is_workspace_shared_volatile:2836` | Volatile/pending authoritative overlay remains resident and distinct from external persistent cache. |
| `free:2843` | Real delete/rollback lifecycle. Do not implement eviction using `free` or `clear_live_slot_for_volatile_gc`; those affect logical lifetime/handles. |
| `promotion.rs::PromotionAttempt::rollback:74` | Promoted allocations pinned until rollback; eviction cannot make rollback skip cleanup. |
| `promotion.rs::promote_transaction_object_graph_in_attempt:201` | Refreshes source; volatile source/previous staged state pinned through attempt. Pending promoted children resolved without forcing unrelated persistent slots. |
| `state.rs::read_object_payload:3980` | Preserve current-versus-snapshot routing; demand loading may refresh current metadata but must not overwrite visible MVCC payload. |
| `state.rs::persistent_gc_commit_delta:4569` | `if let Ok(slot)` can skip unloaded child edge. Use authoritative metadata and propagate lookup errors. |
| `object_gc.rs::PersistentObjectMarker::mark_step:359` | Child refreshed before lookup; demand acquisition plus error/absence/nonpersistent distinction. |
| `object_gc.rs::PersistentObjectMarker::seed_root:427` | Root refreshed before lookup; same rules, with root error reporting preserved. |

Concrete API split proposed for implementation (names illustrative):

```rust
fn resident_slot(&self, id: ObjectId) -> Option<&ObjectTableSlot>;
fn object_metadata(&self, id: ObjectId) -> Result<Option<ObjectMetadata>>;
fn with_object_record<R>(
    &mut self, id: ObjectId, budget: &mut ResidentBudget,
    f: impl FnOnce(&ObjectMetadata, &RecordView<'_>) -> Result<R>,
) -> Result<Option<R>>;
fn evict_persistent_step(
    &mut self, cursor: &mut EvictionCursor, work: usize,
) -> Result<EvictionReport>;
```

`object_metadata` must overlay local volatile/uncommitted state, committed
runtime overlay/tombstones, then immutable directory. `Result<Option<_>>`
distinguishes error from authoritative absence. `with_object_record` holds source
and record leases through the callback; shared/concurrent callers may need an
explicit owned guard. No borrowed record/handle may escape beyond its lease.
Read-only existing methods cannot acquire a mutable cache by accident: either
change callers to the acquisition API or implement carefully synchronized cache
interior mutability with no I/O under conflicting runtime locks.

Required installation changes:

* `T/state.rs::install_recovered_external_objects:4988` initializes external
  authority, then drains `load_external_directory_step(...,1024)` at :5020 until
  **all** slots exist; remove this eager handoff together with the call migration.
  Root validation can use directory metadata; the subsequent edge-validation
  loop must stream directory identities and guard one source/range at a time.
* `T/object_table.rs::install_persistent_object_directory_entry:2505` must reserve
  slot + record + layout/view bytes before installing; separate resident count
  from logical live-object count. Cache eviction erases a resident map node and
  record but preserves aliases, type bindings, identity/frontiers and committed
  authority. Do not convert a clean eviction into an explicit `None` tombstone.
* Replace `ObjectHeap.records` history vector for evictable records with a
  bounded generational arena/stable indirection scheme. Validate stale handles on
  reuse; `discard_unreferenced_record:698` alone releases source but not vector
  history. `compact_records:158` is a whole-set second heap+remap, unsuitable as
  the routine bounded eviction mechanism.
* Until alias maps are independent of resident slot lifetime, aliased slots must
  be pinned. After the split, aliases pin stable identity and only active views
  pin backing. Always pin volatile/dirty objects, new allocations, promotion
  reservations, publication/copy transitions, active readers and active or
  suspended workspace state. Pin exhaustion returns a declared capacity error
  or backpressure; it cannot evict required state or admit an unsafe transaction.
* Each store owns a table (`store.rs:497`), while directory authority is shared.
  Budget aggregate per-store caches or state their multiplicity. Cross-store
  refresh must retain old source leases while replacing cached current backing.
  MVCC history remains independent of this cache.

## Recovery handoff that must change with lazy slots

1. `M/recovery/directory_replay.rs::replay` traverses the raw directory and sorts
   all committed tail events before reading winners. Preserve that ordering:
   covered or redirected sources may already be retired. `ObjectReplayBuilder`
   groups by object/version and validates conflicting ordinary publications;
   relocation redirects must not erase origin conflicts.
2. `FileObjectDirectory::lookup/get/next_id_after/next_after`
   (`M/recovery/object_index.rs:394` onward) provides raw identity seek and
   materialization separately. Runtime `next_persistent_directory_candidate`
   (`T/region_runtime.rs:938`) chooses the overlay/tombstone **before** reading
   the base source. Preserve this for an evicted slot too; do not load retired
   base backing and subsequently discover the newer overlay.
3. `install_external_persistent_winner_directory` (`T/region_runtime.rs:914`)
   installs authority/high-water without copying it. Startup should install this
   authority and layout index, then load only explicitly pinned bindings/demanded
   objects; iterating `next_after` and installing every slot defeats it.
4. `RuntimeDirectoryReplay` (`T/state/directory_gc.rs:191`) and
   `rebase_committed_persistent_winner_directory` / `drain_rebased_directory_step`
   (`T/region_runtime.rs:986,1020`) switch authority then incrementally drain old
   maps and reconcile loaded slots while user access remains excluded. Keep
   exact previous/attempted-head resolution; on failure before publication, do
   not overwrite newer runtime versions with an unchanged old durable base.
5. `recover_region_with_options` (`M/recovery.rs:329`) still drains its external
   winner index into resident `winners` and classifications. Replace that
   compatibility output boundary and its consumers together. Replacing the
   sorter alone does not bound reopen memory.
6. `GcPageRef::validate` (`T/durable_gc/page_store.rs:100`) caps encoded records at
   64 KiB **before** `read_gc_record_in_view` allocates (`T/persist/gc_pages.rs:397`).
   Preserve generation/incarnation/extent/tail checks. Account multiple copies:
   `GcPageReader::read_page` reads bytes, decodes a record, then copies payload.
   Object reads/array decoding need independent length/range budgets; the GC
   page cap is not a cap on all object or legacy record reads.
7. `Workspace::Drop` removes scratch trees synchronously
   (`M/recovery/external_index.rs:59`). RAM-bounded scratch sorting can still have
   unbounded cleanup work and filesystem pressure. Define scratch quota and
   restart cleanup/adoption policy; trace partial I/O failures and stale dirs.

## Measurable acceptance contracts and test hooks

These are proposed gates for the remaining work, not a repeat of the completion
plan. Parameters must be emitted with each run: object-slot byte budget `S`,
payload/record-handle budget `H`, mutable metadata budget `O`, recovery buffer
budget `R`, collector budget `G`, scratch quota `D`, maximum admitted pinned bytes
`P`, per-call work units `W`, and format/region/record-size limits. Implementation
must either satisfy the declared reservation or return an explicit retry/error
**before** unsafe mutation; silently growing a map is a failure.

| Gate | Concrete experiment and pass condition | Existing location / added hook needed |
| --- | --- | --- |
| M1 trace completeness | Empty create/open, one object, batch updates, layout install, undo commit/abort, forced rollover, GC page publish, relocate, retire/reuse, growth and repair. Every successful persistent write has exactly one ledger class; per-class bytes sum to backend total. | Semantic events `T/persist.rs::RecordingBackendEvent`; add physical semantic tags at `B::write`, mapping/flush/fence and auxiliary writers. Trace must be bounded/streaming. |
| M2 small-change dependency contract | Hold changed IDs/pages fixed while increasing unrelated objects and sparse maximum IDs. Unchanged directory writes zero replacement directory leaves/paths. For `k` changed leaves and tree height `h`, record actual new leaves/ancestors, shared references, cut/manifest bytes separately; assert the design's stated bound (e.g. at most `k` leaves + `k*h` ancestors before path sharing), not a whole-directory rewrite. | `DirectoryBuilder`/`ContextBuilder`, `T/state/directory_gc.rs::capture_objects`; parent must supply stable-key format + exact shared-page membership contract before slot/overlay spill is built. |
| M3 idle reopen | Same fixed pinned working set and `S,H,O,R,G`, store 10x and 100x more objects/history, including IDs 0 and 1,000,000,000. Assert idle loaded-slot/record counts stay within cache reservations and no all-winner install loop executes. Total RAM separately includes declared roots/layouts/block tables; any proportional component remains an open bound. | Startup streaming regression `T/region_runtime.rs::directory_rebase_streaming_startup_charges_candidates_without_winner_vector`; add eager-install count and per-owner allocation peaks, not an RSS-only assertion. |
| M3 churn/eviction | Working set > cache with constant pins; repeat load/evict N times. Assert metadata/payload/handle capacities plateau within `S,H`, aliases retain same object identity and current version, no stale `TxRecordHandle` resolves after reuse, and reloading never reuses a burned version/ID. | `ObjectHeap::discard_record/compact_records`, alias tests, table reconcile. Need deterministic tiny cache and pin-reason hooks; test both default/MVCC. |
| M3 authoritative errors | Evict object; inject missing scratch index, corrupt directory/child, stale generation, corrupt large length, missing layout, I/O failure. Access returns error distinct from absence and restores reservation/pin counters; allocation is refused before exceeding configured read buffers. | `gc_access_missing_external_index_is_error_not_absence`, `context_rejects_out_of_bounds_root_refs_before_io`, `context_rejects_out_of_bounds_child_refs_before_child_io`; add all lazy-demand entry points to these oracles. |
| M3 bounded replay | Transaction longer than `W`, many streams, undo loose ends, legacy formats and multi-region recovery. Every public recovery step yields after <= `W` declared units plus a separately stated constant transition bound; peak sum of all builder/worker buffers <= `R`. No final `collect` of objects/nonobjects/streams. | `M/recovery/paged_tests.rs::bounded_scan_rereads_large_transaction_before_emitting`, `bounded_scan_late_pending_commit_cannot_be_skipped`, `bounded_scan_rejects_grouping_across_retired_gap`; expose step state through full recovery API and consumer installation. |
| M3 overlay pressure | Touch/abort more distinct IDs/root keys than `O` admits, including deleted IDs and burned versions. Assert bounded spill, bounded merge/destruction, exact versions/frontiers after restart, and safe admission failure if scratch/reserve unavailable. | `T/region_runtime.rs::directory_rebase_drain_budget_preserves_burned_versions_and_frontiers`, `directory_rebase_cursor_selects_overlay_before_retired_base_materialization`; add byte budget and spill-failure hooks. |
| M4 sustained reclamation | Fixed live population + bounded pins, repeated object updates/deletes/moves for many cycles; physically retire and reopen periodically. Plot obsolete bytes by dependency and assert declared envelope `E(live,pins,reserve,tail thresholds)` stops depending on cycle count. New relocation tail must not retain every unrelated raw-copy chunk. | `T/persist/gc_directory_retirement.rs`, `gc_retirement.rs`, `gc_copy.rs`; add exact endpoint-membership and retention-reason counters. Do not claim total disk bound while root/layout/linear/undo/mixed-transaction logs lack replacement authority. |
| M4 reserve admission | Near-full region: reserve enough for max in-flight copy, COW paths, manifests, retirement log/checkpoint and retry. Refuse maintenance/app allocation before reserve debt becomes unrecoverable; crash at reservation/commit/release/reuse. | Allocator `alloc_chunk_for_kind`, cleaner preflight/allocate, `PersistentGcRegion::gc_retire_generation`; add reserve-class counters and deterministic out-of-space injection. |
| M5 restart work | Crash after each copy increment, durable relocation, cache release, retirement block and generation reuse. Resume next safe step with <= declared `W_restart` repeated probes/copy bytes, independent of completed heap history. Rescan from whole region on every interruption fails this contract unless explicitly the supported bound. | `fail_after_next_copy_increment_for_test`, `fail_after_next_relocation_commit_for_test` in `T/durable_gc/cleaner.rs`; add post-release/partial-retire/lost-ack fault points. Cursor must include incarnation, region, generations and authority boundary. |
| M5 scope limits | At 64 KiB encoded record / 16 source blocks / source region zero boundary, verify current retain/reject policy before writes; test just below/equal/above. Expand only with bounded range CRC/validation/copy and region-local addresses. | `T/durable_gc/cleaner.rs`, `T/persist/gc_copy.rs`, `M/block_region/gc_copy.rs`, `T/persist_region_set.rs`. Copy-increment budget alone cannot hide whole-record read/CRC. |
| M6 optimization comparison | Re-run exact M1 workloads after each append/checkpoint replacement. Zero unclassified writes; compare overwritten bytes, backward/nonadjacent transitions, duplicate flush coverage, total bytes/flushes **and** extra read/replay/scratch work. Record measured deltas without assuming improvement. | Physical trace + all ledger classes. If any required R write remains, either resolve it or obtain an explicit design-scope revision; immutable GC payload append alone does not pass. |
| M7 crash/identity qualification | Fault before/after every durability edge with persisted-byte emulator; old/new complete authority only. Equal-version conflicting ordinary publications fail, covered retired sources are not touched, required missing dependencies fail closed; alias/layout/version oracle agrees after restart. Retain seeds, actual config and trace/hash artifacts for each supported backend/config. | `M/recovery/paged_tests.rs::directory_base_tail_redirect_precedes_retired_original_and_intermediate_reads`, `directory_tail_conflicting_same_version_publication_is_not_a_relocation`, `directory_corrupt_latest_manifest_never_falls_back`, `directory_covered_mixed_transaction_keeps_root_and_commit_count`; existing TLA+ positive/negative controls complement, do not replace, runtime faults. |

## Blocking design decisions and risks

1. **Allocator journal bootstrap recursion (M6).** A new allocation/retirement
   append itself needs space and a durable authority for that space. Reserve
   fixed journal segments/emergency publication capacity and specify checkpoint
   discovery/rotation before deleting block-table updates. Otherwise append
   conversion can deadlock or reuse a block still referenced after a crash.
2. **Whole-runtime memory boundary (M3).** Object cache eviction cannot erase
   region-sized block/line tables, unbounded roots/layout registries, handle
   history or stream discovery. Either implement their paging or publish explicit
   capacity/pin limits in the contract. Report total and component peaks; do not
   relabel these allocations fixed merely because the benchmark fixes them.
3. **Miss versus death (M3).** `live_slot` currently means a materialized live
   entry. Several callers swallow its errors as missing/false. Eviction without
   migrating these callers can drop roots, skip a bridge, allocate a duplicate
   identity or misreport persistence. Authoritative errors must propagate.
4. **Version reservations and aborted IDs (M3/M6).** A committed winner index
   cannot reconstruct newer burned reservations for absent objects. Decide their
   lifecycle, spill and restart scope. Rebase already preserves them; do not
   weaken this during eviction or replace allocation frontier with live maximum.
5. **Parent's incremental-directory format (M2 → M3/M4/M6).** Lazy loading and
   overlay spill require stable keyed lookup and raw-ID seek; shared immutable
   pages require exact membership across generations/failed attempts. Positional
   leaf membership cannot simply be retained for a structurally different COW
   tree. Version old fixtures explicitly; corrupt unsupported data cannot look
   like an empty heap.
6. **Commit marker redesign (M6).** Existing scanners use final LP plus entry
   CRC and transaction grouping. A separate commit record must cover transaction
   boundaries and all streams; it cannot be made visible before object/layout/
   undo dependencies. Lost-ack recovery must identify exact attempted head.
7. **Tail/generation reconstruction (M5/M6).** Discarding mutable tails requires
   an unambiguous committed/staged append boundary, extent CRC and sequence/
   generation high-water. A retired tail or orphan repair cannot permit stale
   reference resurrection. Generation exhaustion remains non-reusable, not a
   wraparound optimization.
8. **Retention of nonobject authority (M4).** Roots/layouts/linear sizes and undo
   share transaction/log dependencies with objects. Object covered cuts alone
   cannot retire the whole mixed transaction. Every retained class needs a
   replacement authority and exact closure proof before claiming bounded disk.
9. **Budget nesting and cleanup (M3/M5).** `while !step(...) {}` inside recovery,
   full validation, full heap compaction, scratch directory removal and old-state
   drops can hide unbounded work. Budget the outer call and simultaneous owners,
   including failure cleanup. Scratch full/I/O faults require safe restart with
   original durable dependencies still retained.
10. **Linear memory writes (M6).** Current undo protocol deliberately overwrites
    application-selected linear addresses. Removing all nonsequential writes
    implies redo/COW/page mapping and compatibility semantics beyond GC metadata.
    This is a concrete scope decision, not an append-labeling change.

## Audit reproducibility and handoff

Read-only inspection used `rg` for persistent `write`/`flush`/`fence`/`set_len`/
`sync_all`, allocator/meta/header callsites, allocation containers, and
`live_slot(` across runtime. Read implementation bodies at each anchor; comments
alone were not treated as performance evidence. No benchmark numbers were
manufactured and preceding validation counts were not rerun here.

Parent integration order: preserve/trace the baseline; settle keyed-directory
lookup/cuts/shared-membership format; migrate authoritative slot/metadata reads
and pin guards; cap handles/overlays/recovery consumers; then optimize the
physical write classes against the same trace. This document is the sidecar
artifact for milestones 1/3/6, not completion evidence for those implementations.
