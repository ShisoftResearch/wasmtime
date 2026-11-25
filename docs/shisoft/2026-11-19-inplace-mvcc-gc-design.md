# In-place homes with MVCC and concurrent GC: one version store, delayed install

Status: design only, nothing implemented. Worktree `.worktrees/generic-addressing-2026-11-19`
(HEAD 3548fc2f5d, plus an uncommitted edit to `mvcc/recovered_install.rs` that I did not touch).
Paths are relative to `crates/wasmtime/src/runtime/` unless they start with `docs/`, `tests/` or
`crates/`. `T/` = `transaction/`, `V/` = `vm/`. Line numbers are as read on this HEAD.

Options (from the request):
- (A) Undo + MVCC: home = newest; older versions are pre-images; drop when no snapshot is older.
- (B) Redo + MVCC, Zero style: newest committed image is uninstalled; home = older base; install
  waits for the oldest-snapshot watermark.
- (C) Concurrent marking (ParallelSnapshot / RetainedGraph) for Undo and Redo; copy/compaction stays
  in the exclusive tail (`PagedPostmark::InPlaceCompact`).

---------------------------------------------------------------------------------------

## Part 1. Answers

### Q1. Where MVCC snapshot reads get old versions today

**RAM chains only, for persistent and volatile objects alike. Nothing is read from durable records.**

- One table `objects: ObjectVersionTable` of `VersionChain<Arc<ObjectPayload>>` keyed by `ObjectId`
  (`T/mvcc/domains.rs:85-90`, `:438-470`). `Version { commit: Arc<CommitRecord>, value }`, newest first
  (`T/mvcc/version_chain.rs:9-16`). `CommitRecord` is one atomic u64: 0 pending, MAX aborted, else the
  timestamp (`T/commit_record.rs:18-35`).
- Persistent objects (Zero + MVCC): the chain is created lazily by the first writer in
  `prepare_object` (`T/mvcc/domains.rs:1016-1049`): `current()` (the live object-table read of the
  slot's mapped record) is cloned into a *baseline* version, then the pending version is pushed. Every
  later version is a full payload clone in RAM, including the newest, which duplicates the durable
  record. The durable side is separate: `prepare_mvcc_object_payload_publications`
  (`T/state.rs:5628`) emits out-of-place publications (new records), and the chain never refers to them.
- Volatile objects: same table, same `prepare_object`; `current()` reads the volatile heap. They are
  `GranuleId::VolatileObject` for CC (`T/granule.rs` via manual 1.1) but share `domains.objects`.
- Reader whose snapshot predates the latest version: `read_object_request`
  (`T/mvcc/domains.rs:451-468`) takes the global `domains` mutex. If a chain exists it returns
  `chain.read_visible(snapshot)` (newest committed version with `ts <= snapshot`,
  `T/mvcc/version_chain.rs:41`). If none is visible it returns `None`, and "does not use a newer current heap
  body as a fallback" (`:459-461`); the caller turns `None` into "object is not visible at transaction
  snapshot" (`T/state.rs:5360-5362`). If there is no chain it calls `current()` under the same mutex. The
  table-cache path does the same with `select_object_for_table` (`T/mvcc/domains.rs:472-482`,
  called at `T/state/table_mutator.rs:399-401`).
- Directory versions (`directory_version`, `slot.version`) are used only to validate CC reads
  (`T/state.rs:5345-5347`, `T/object_table.rs:1214-1254`), never to locate an old version. The shared
  directory holds exactly one `record_source` per object (`T/object_directory.rs:31-39`).
- Does any MVCC structure assume one durable record per version? **No in ObjectTable addressing.**
  The chains, the coordinator (`T/mvcc/coordinator.rs`), pruning (`T/mvcc/gc.rs:76`) and the rebase hold
  only RAM values and timestamps. Only offset builds tie MVCC to physical history
  (`T/mvcc/gc.rs:326-327`, `T/mvcc/recovered_install.rs:1-4` "native extern history"; direct chains).
  Undo/Redo already require ObjectTable addressing (`T/logging/mod.rs:440-443`), so those paths never
  meet in-place homes.
- Precedent in the tree: linear memory already runs "in-place home + undo log + RAM version chains"
  under Zero + MVCC (`V/libcalls.rs:2371-2406` install, `:2454-2505` `publish_mvcc_memory_undo_if_needed`,
  rollback from `prepared.predecessor`). Objects under Undo + MVCC are the same pattern.
- The persistent-GC side of MVCC is "current state only": the GC view "exposes no object payloads,
  version chains, or roots" (`T/object_gc.rs:35-40`) and a full admission rebases (clears all chains,
  `T/state/gc_admission_mvcc.rs:50-60`, `T/mvcc/gc.rs:154-170`).

### Q2. Must pre-images / uninstalled versions be durable?

Split by purpose:

| Need | Durable? | Why |
|---|---|---|
| MVCC old-snapshot reads (A, B) | **No, RAM only.** | No snapshot survives a crash; recovery already discards all chains (`T/mvcc/recovered_install.rs:46-55`) and baseline-stamps recovered current values. |
| Crash rollback (Undo) | Yes, already | The undo image is logged before the home write (`T/state.rs:2549-2566`, body = whole old record, `T/object_table.rs:149-164`). It is retired at commit (`T/state.rs:2796-2830`). RAM pre-images are a *second copy*; the durable one keeps its current lifetime. |
| Crash replay (Redo) | Yes, already | The after-image is durable before the commit LP; recovery replays the newest committed image per object if its body is present (`V/memory/tmemory/recovery/undo_recovery.rs:84-135`, `:163-215`). **With delayed install the log chunk of an uninstalled image must outlive the install**, i.e. `finish_tmemory_redo_install` (`T/state.rs:2590-2598`) must move from "end of the commit" to "end of the install". Image-log block retirement is already gated on "no image-chunk retirement outstanding" (`T/state.rs:2837-2870`, `T/region_runtime.rs:2541`). |
| GC E view, ParallelSnapshot | **No** | E is restarted from scratch after a crash. An unfinished interleaved cycle over in-place homes must be abandoned and recaptured (see 5.4), because homes changed after E. |
| GC E view, RetainedGraph | Only if we want to *resume* E marking after a crash | Its E marks are durable checkpoints. A RAM-only store forces abandon + recapture on crash (correct, loses progress). Durable retention is the 5-6 week "retained undo images" design (`undo-incremental-gc-design.md`) and is **not** needed for correctness. |
| MVCC "latest committed ts per object" for certification | No, but must not be lost until rebase | `latest_committed_timestamp` for `Object` granules reads the chain (`T/mvcc/domains.rs:761-775`). |

**Conclusion: the version store is RAM-only.** Durability is needed only for (1) the undo image until commit,
(2) the redo image until its install, and (3) log blocks while (2) holds. The thesis cost of (2) is "log blocks
retained" and "install delay".

### Q3. How an in-place object's location resolves today

- Per-Store slot: `ObjectTableSlot { version, persistent, current_record: TxRecordHandle, ... }`
  (`T/object_table.rs:48-59`). For a persistent mapped object the record's storage is
  `ObjectRecordStorage::PersistentMapped { source, data_record_offset, record_len, location }`
  (`T/object_heap.rs:1132-1153`). Every read goes `heap.read(slot.current_record, ..)` straight to the mapped
  bytes (`T/object_table.rs:1920-1971`), so an in-place write is visible to every Store at once.
- `object_home_update` (`T/object_table.rs:2348-2392`) re-encodes the payload with the home's own
  `header.version` (`home_version`, "never changes after the first commit", `:157`), and fills
  `ObjectHomeUpdate { object_id, logical_id, kind, type_layout_id, home_version, data_record_offset,
  before, after }` (`:149-164`). `data_record_offset` is the home's position in the mapped region.
- Undo: `install_homes_before_commit` -> `write_object_home` -> `DurableSink::overwrite_object_home`
  (`V/libcalls.rs:1386-1405`, `T/state.rs:2568-2583`) before the LP. Redo: the same call after the LP
  (`V/libcalls.rs:7790-7850`, via `CommitSequence::finish_after_commit`, `:1407-1425`). After either,
  `note_home_updated` bumps only the local slot version (`V/libcalls.rs:1608-1611`,
  `T/object_table.rs:3002-3012`); the directory's `record_source` and `directory_version` do not change
  because the location does not.
- So today **there is no pointer to switch**: location == home, always. Redo has no uninstalled-image state at
  all, because it installs before the commit returns.

How Redo points at an uninstalled image (two options):

1. **Recommended: chain head in the version store, slot untouched.** Reads check the store first (4.3);
   absent chain or `InHome` head means "read the home as today". Install = write home, then flip the
   chain's head from `Bytes(after)` to `InHome`, both under the object's shard lock. The slot,
   `current_record`, directory entry, GC inventory and table-borrow caches are unchanged. Readers are
   atomic because the home write and the flip happen under the same shard lock that readers hold while
   they read (4.4). Recovery is atomic because RAM state is irrelevant to it: durable truth is home +
   redo log, replay is idempotent (a torn install is overwritten by replay; the body is retained until the
   install is flushed).
2. Zero-literal: repoint `slot.current_record` to a new `ObjectRecordStorage::LogImage` handle and publish a
   new `PersistentObjectDirectoryEntry` (`T/object_directory.rs:31`) with a bumped `directory_version`, so
   other Stores adopt it through `refresh_persistent_object_from_shared_directory`
   (`T/object_table.rs:1214-1254`: adopts when `entry.directory_version > slot.version`). Install repeats the
   bump to point back. Costs: two directory bumps per commit, a per-Store refresh per read, a second record
   source the GC inventory and `validate_materialize` must understand, and the old snapshot still needs the
   home through some other route. I would only do this if the thesis wants the literal Zero analogy.

### Q4. Everything that forbids MVCC with in-place homes, or forces Reference GC

| # | Site | Today | Becomes |
|---|---|---|---|
| 1 | `T/logging/mod.rs:436-439` (`validate_in_place_components`) | rejects `Mvcc` visibility | allowed iff the scheme's `VERSION_STORE != None`. Message kept for builds without the store. |
| 2 | `T/logging/mod.rs:440-443` | requires ObjectTable addressing | keep (direct offsets keep physical chains) |
| 3 | `T/logging/mod.rs:444-451` | rejects `OptimisticValidation` and `TimestampOrdering` | keep in step 6; later relax **only with MVCC**: persistent object reads do not enter CC under MVCC (manual 1.5, `T/state.rs:5330-5362`) and go through the store protocol, and committers are serialised per object by the certification permit held through publish (`V/libcalls.rs:2099-2106`, `terminal.certification`). Judgement item, optional. |
| 4 | `T/logging/mod.rs:83,247-248,277-278` `REQUIRED_COLLECTOR`, check at `:452-457`, default at `T/collector.rs:48-66` | Undo/Redo accept only `Reference` | replace by `ALLOWED_COLLECTORS: &[Collector]` = `[Reference, RetainedGraph, ParallelSnapshot]`; default stays `Reference` (keep Zero-equivalent behaviour for existing suites). |
| 5 | `T/logging/mod.rs:81` `CERTIFIED_COPY_ALLOWED = !IN_PLACE_OBJECTS` and consumers `T/durable_gc/cleaner.rs:176-189`, `T/state.rs:7529-7531`, `:7629-7680` | disables the sliced cleaner and control capture; whole-dead then `InPlaceCompact` | **keep unchanged.** Copy/compaction stays in the exclusive tail. |
| 6 | `Cargo.toml:187-188` | `transaction-logging-undo/redo` imply only `transaction-gc-reference` | no change; `transaction-gc-parallel` / `-retained` (`:202-203`) are added by the user. `collector.rs:208,228` `AVAILABLE` already follows the features. |
| 7 | `V/libcalls.rs:1284-1425` `CommitSequence`, all `#[cfg(not(feature = "transaction-mvcc"))]`; the MVCC commit (`:1693`, `:2087`, `:2129-2285`, `:2371-2406`) has no home updates | there is no in-place commit under MVCC | add home install/rollback/register to the MVCC terminal state machine (step 6). `prepare_mvcc_object_payload_publications` (`T/state.rs:5628`) must route persistent mapped objects to `ObjectHomeUpdate`s as `commit_object_payloads_into_with_homes` does (`T/state.rs:5564`). |
| 8 | `T/state/gc_admission_mvcc.rs:28` -> `coordinator.begin_gc_barrier` (`T/mvcc/coordinator.rs:198-206`) | every GC admission, even `RetainedTrace`, fails if any snapshot or pending commit exists | for in-place + interleaved marking, slices must not need quiescence: split a "trace barrier" (blocks nothing, registers pins) from the full-rebase barrier (step 7). Judgement item and a likely liveness trap: with this gate a long-lived snapshot starves marking. |
| 9 | `T/state/gc_admission_mvcc.rs:50-60` full rebase | clears all chains | also drains the store for Undo (drops all pre-images; fact `DRAINED_AT_FULL_REBASE`). Redo is not drained here: installing needs a Store sink, so the GC call drains Redo after its collection (`store/gc.rs`). (Corrected in Phase B4; the earlier text said the rebase drained Redo too, which the code never did.) |
| 10 | `T/region_runtime.rs:1775-1790, 1950-1965, 2193-2204` (`!retains_graph() && attached_stores == 1 && user_commits() == 0`) | guard exclusive source retirement, capture session and the quiescent cleaner | keep: they protect the exclusive tail, which is unchanged. |
| 11 | `T/state/reference.rs:94` `ensure!(!cycle.interleave)` | Reference needs a stable graph | keep (Reference stays synchronous). |
| 12 | `T/state.rs:6251-6300` (`prepare_durable_gc_recovery`, `recover_paged_gc_from`) | rebuilds the E view over on-disk homes | for in-place, an unfinished interleaved cycle is abandoned and recaptured (5.4). |
| 13 | `T/state.rs:2796-2870` `finish_commit_lp_cleanup`, `retire_committed_image_logs`; `T/region_runtime.rs:2527-2560` | image retirement at commit | Redo: retirement moves to install completion. Both: no change when the store holds nothing. |
| 14 | `T/logging/tests.rs:40-80` `in_place_schemes_reject_unsupported_components`; ignored tests "needs GC behaviour in-place logging excludes" (`T/state/retained_closing/tests.rs:93`) | assert rejection | invert for the new combinations; add in-place variants. |
| 15 | `T/state/table_mutator.rs:281-440`, `T/object_heap.rs:465` `borrow_current_table_record` | borrows a record in the mapped home without a lock | under in-place + MVCC/GC, must take the shard read lock for the borrow's lifetime or fall back to the copy path when an entry exists (see risk R3). Not verified: I did not read the borrow protocol in full. |

---------------------------------------------------------------------------------------

## Part 2. Design

### 2.1 The invariant that makes A, B and C one mechanism

For an object with home bytes `H` and a totally ordered sequence of committed images `v1 < v2 < ... < vn`
(commit stamps `t1 < ... < tn`), let a *pin* be a stamp `p` that some reader needs to see (an MVCC snapshot
timestamp, or the GC's E stamp). The version `v_k` is *needed* iff some pin `p` has `t_k <= p < t_{k+1}`.

- Undo (A): the home holds `vn`. Writing `v_{n+1}` overwrites `vn`. Keep `vn`'s bytes (the pre-image)
  iff some pin satisfies `t_n <= p < t_{n+1}` (or `t_{n+1}` is not yet published: pending counts as +infinity,
  so any snapshot may need it).
- Redo (B): the home holds `v_k` (the base). Installing `v_{k+1}` overwrites `v_k`. Install `v_{k+1}` iff
  **no** pin satisfies `t_k <= p < t_{k+1}`, i.e. `min pin >= t_{k+1}`. Until then `v_{k+1}...` live as
  uninstalled images.
- Both: the same predicate, `state_before_needed(t)`. This is the existing prune rule
  (`prune_for_horizon` keeps all versions newer than the horizon plus one committed predecessor,
  `T/mvcc/version_chain.rs:105`) applied to a chain whose entries hold *either* bytes *or* the marker "this
  version is the home".

The collector's E is just one more pin: stamp `E`, held from capture until the replacement authority is durable.
So "marker reads E from the pre-image store (Undo) or the not-yet-overwritten home (Redo)" is the same
read function as an MVCC reader at snapshot `E`.

### 2.2 Data structure: `HomeVersionStore`

New module `T/home_versions.rs`, compiled `cfg(any(feature = "transaction-logging-undo", feature =
"transaction-logging-redo"))`, so Zero builds do not change.

```rust
pub(crate) enum HomeBody {
    InHome,                       // this version is what the home holds right now
    Bytes(Arc<[u8]>),             // a complete object record (same length/header as the home)
}
struct ObjChain {                 // newest first, reusing the generic chain
    chain: VersionChain<HomeBody>,       // Version { commit: Arc<CommitRecord>, value }
    home: HomeLoc { data_record_offset: u64, logical_id: u64, home_version: u32, record_len: u32 },
}
pub(crate) struct HomeVersionStore {
    shards: [RwLock<ShardState>; 64],    // shard = object_index % 64
    generation: [AtomicU64; 64],         // bumped on every insert/flip; seqlock for lock-free probes
    pins: PinSet,                        // see 2.3
    counters: HomeStoreCounters,         // part 6
    mode: HomeVersionMode,               // Undo: PreImage ; Redo: DelayedInstall
}
struct ShardState { chains: HashMap<ObjectId, ObjChain> }
```

- `VersionChain<T>` and `CommitRecord` are moved out of the MVCC gate (step 0): `T/mvcc/version_chain.rs` is
  inside `#[cfg(feature = "transaction-mvcc")] mod mvcc` (`T/mod.rs:69-70`), while `T/commit_record.rs` is
  already ungated (`T/mod.rs:49`). Moving the generic chain to `T/version_chain.rs` keeps MVCC byte-identical.
- **Why `Arc<[u8]>` and not `Arc<ObjectPayload>`.** The pre-image (`ObjectHomeUpdate::before`) and the redo
  image (`after`) already exist as `Vec<u8>` at commit (`T/object_table.rs:2373-2392`). Moving them into an
  `Arc<[u8]>` costs no extra copy; decoding happens only on an old read (`object_heap::read_cost_decode`,
  `decode_payload_bytes_for_recovery`, `T/object_heap.rs:2097,2145`; to be wrapped as
  `decode_record_bytes -> ObjectPayload` in step 2). The collector's edge scan can run on the same bytes.
- Chain shape. Undo: `[ (c3, InHome), (c2, Bytes(state after c2)), (c1, Bytes(...)) ]` — pre-image of `c3` is the
  value stored under `c2`. Redo: `[ (c3, Bytes(after3)), (c2, Bytes(after2)), (c1, InHome) ]`. In both,
  `read_visible(s)` (existing, `T/mvcc/version_chain.rs:41`) returns the right entry for snapshot `s`.
- Stamps. With MVCC the `Arc<CommitRecord>` is the transaction's MVCC commit record and stamps come from
  the coordinator (`T/mvcc/coordinator.rs:478`). Without MVCC the commit path creates a `CommitRecord` and
  stamps it from a runtime `home_clock: AtomicU64` at the commit LP (non-MVCC builds have no timestamps
  today; E is captured under exclusive admission with no pending commits, so a clock value is a valid E
  stamp). `latest_committed_timestamp(Object)` (`T/mvcc/domains.rs:774`) must also consult the store
  (in-place persistent objects have no chain in `domains.objects`): it returns the chain's newest committed
  stamp, else baseline. The chain stays resident after its entries are pruned (like today's chains, "known
  limit" manual 1.11) until rebase, because certification needs the last commit stamp.

### 2.3 Ownership, locking, pins

- Owner: **`TransactionRegionRuntime`** (one per region, shared by every attached Store), next to
  `deferred_linear_undo_cleanup` and `object_image_version` (`T/region_runtime.rs:2267`; lock order
  `gc_state -> store shard -> coordinator`, documented beside `SourceLeaseRegistry`,
  `T/region_runtime/source_leases.rs:1-12`). A per-Store owner would be wrong: another Store's reader or the
  collector must see this Store's pre-image, exactly as it sees the home today.
  Without a shared runtime (volatile/unshared store) the code already refuses in-place homes
  (`T/state.rs:2557-2562` "in-place object homes require a shared region runtime"), so no fallback owner is needed.
- Locks: a 64-way sharded `RwLock` (not the MVCC `domains` mutex; that mutex stays as is for non-in-place
  data and for baseline bookkeeping). Readers hold the shard read lock only while reading an `InHome` or `Bytes`
  body. Writers hold the shard write lock to register, flip or prune. Pruning visits one shard at a time.
  No lock is held across a disk flush: the Undo home write happens after the entry is registered and the lock is
  released (4.2 explains why that is safe); the Redo install holds the shard write lock across the memcpy +
  `commit_range` flush of one record (bounded, ~1 record).
- `PinSet`: `fn min_pin(&self) -> Option<Stamp>` = `min(oldest active snapshot, E pins)`.
  - MVCC snapshots: the coordinator's `active_snapshots` (`T/mvcc/coordinator.rs:159-174`, horizon at
    `:221-229`). A new coordinator method `pruning_horizon()` already returns the right value; the store calls it
    (coordinator lock, then no store lock held).
  - GC pins: `Mutex<BTreeMap<epoch, Stamp>>` in `GcCoordinationState` (`T/region_runtime.rs:766-784`),
    activated at capture, released at `RetainedGcAdmission::Finalized` or abandon.
  - A cached `AtomicU64 horizon` is republished by `finish_snapshot`, pin changes and publishes, so the commit path
    reads one atomic. Pins only *decrease* the retirement frontier at begin/activate, never retroactively: a
    snapshot begins at `visible_timestamp` (`T/mvcc/coordinator.rs:164`), which is >= every published stamp, so
    registering it cannot need an already-dropped entry. The pending-commit window is the one exception and is
    covered by "pending counts as +infinity" (2.1).
- Retirement driver: the coordinator's watermark drives retirement/installation from three places:
  (1) `finish_snapshot` (today prunes 8 chains, `T/mvcc/visibility.rs:111-123`) also calls
  `store.advance(horizon, budget)`; (2) commit publish calls `store.advance_object(id, horizon)` for the objects it
  just wrote, so the common no-reader case drops/installs immediately, with zero standing state; (3) GC
  pin release and the rebase call `advance_all`.

### 2.4 Read paths

Common entry `HomeVersionStore::read(id, snapshot, request) -> Option<ObjectReadResult>`:

```
fast path: generation[shard] unchanged and no chain for id  ->  caller reads the home (as today)
otherwise: take shard read lock
   chain = chains.get(id)
   match chain.read_visible(snapshot):
       Some(Bytes(b))  -> decode b, project(request)           // old version, RAM
       Some(InHome)    -> read home bytes under the lock       // current version
       None            -> object not visible at that snapshot
```

- **Current reader (no MVCC, Undo)**: lock-based CC already excludes concurrent writers of the same object
  (`validate_in_place_components` requires lock policies, `T/logging/mod.rs:444-451`), so today it reads the
  home directly. Unchanged. With no pins, the store is empty (2.3 driver), so the fast path costs one relaxed load.
- **Current reader (no MVCC, Redo)**: today the home is installed before the commit returns, so same.
  With the delayed install only under an E pin, a current reader sees `chain.newest committed`, which is `Bytes`
  while uninstalled. Snapshot = `u64::MAX`.
- **MVCC reader, current version, Undo**: newest committed entry is `InHome`, read the home under the shard read
  lock. This replaces `current()` + the `domains` mutex for in-place persistent objects
  (`T/mvcc/domains.rs:451-468` and `select_object_for_table` `:472-482` gain a "store owns this id" branch;
  ownership = `object_table` slot is persistent + mapped, known to the caller, so `current` is not hit).
- **MVCC reader, old snapshot, Undo**: `read_visible` skips newer entries (including the pending writer's
  `InHome` head, whose commit record is `Pending`) and returns `Bytes`. The home may be mid-overwrite; the
  reader never touches it because the entry was registered before the write began (4.2).
- **MVCC reader, Redo**: newest visible is `Bytes` (uninstalled) or `InHome`; both are safe as above.
- **GC marker (C)**: `store.read(id, Stamp::E, ..)`. Same function.
- Reader-vs-writer race, Undo: writer = `insert entry (shard write lock, bumps generation)` then `overwrite home`.
  A reader that found no chain and read the home must re-check `generation` after the read; a changed generation
  means retry through the locked path. A reader under the shard read lock cannot overlap the insert. Since the
  insert precedes the home write in program order and is a release store, any reader that observes torn home bytes
  is guaranteed to observe the changed generation (acquire).

### 2.5 Write paths

**Undo (A and the Undo half of C)** — capture point: `TransactionState::write_object_home`
(`T/state.rs:2568`) is the *last* possible point, but MVCC needs the entry earlier. Choose two places:
- Non-MVCC: at the top of `write_object_home` (`T/state.rs:2568`), before `overwrite_object_home`:
  `store.register_pre_image(commit_rec, update)` which moves `update.before` into `Arc<[u8]>`
  (`update` is `&ObjectHomeUpdate`: take a clone of the Vec once, or change the staging to produce
  `Arc<[u8]>` for both `before` and `after`; the latter is the zero-extra-copy option).
- MVCC: at `prepare` (`begin_prepare`, `V/libcalls.rs:2087`), inside the same domains-lock window that creates
  the pending version today (`T/mvcc/domains.rs:1016-1049`): push `(c, InHome)` and set the previous head to
  `Bytes(before)`. This is where first-committer-wins already serialises per granule (certification permit,
  `V/libcalls.rs:2099-2106`). The home write itself is a new `install_mvcc_home_values` step, sibling of
  `install_mvcc_abortable_current_values` (`:2371-2406`), placed before the LP as for linear memory.
- Abort/rollback before the LP: restore the home from `before` (the durable undo image or the RAM copy), then
  remove the pending head via the existing `remove_aborted_commit_versions` pattern
  (`T/mvcc/domains.rs:193-204`) and re-mark the previous `Bytes` as `InHome`. **Order matters**: restore the
  home first, then flip the entry; reverse order exposes the torn state to the current reader.
- After the LP: publish the commit record (visible), then `advance_object(id)`: drop `Bytes` entries that no pin
  needs.
- Recovery: unchanged (Undo rolls uncommitted images back from the log, `V/.../undo_recovery.rs:84-135`).

**Redo (B and the Redo half of C)**
- `stage_object_payloads` already yields `home_updates` (`T/logging/mod.rs` `stage_object_payloads`,
  `T/state.rs:5564`). `publish_object_image_before_commit` (`T/state.rs:2549`) logs the after-image as today.
- Register before the LP, invisible: `store.register_after_image(commit_rec, update)` pushes
  `(c, Bytes(after))` on top of the chain (creating `[(c, Bytes(after)), (baseline, InHome)]` if absent).
  The commit record is `Pending`, so nobody sees it; the `Pending` head also blocks install.
- At the LP the record is published (MVCC: coordinator `publish`; non-MVCC: `home_clock.fetch_add`). Then
  `try_install(id)`: while the oldest uninstalled version `v` has `min_pin >= stamp(v)` (and, for C, `v`'s object
  is not E-pinned): take the shard write lock, `overwrite_object_home(v)` (the existing durable write, which
  flushes), set `v` to `InHome`, drop the older `InHome`/`Bytes` (prune), release the lock, then
  `finish_object_install(txid)` (see below). The no-pin case degenerates to exactly today's post-LP install.
- `note_home_updated` (`V/libcalls.rs:1608`) stays at the commit; it is the CC version bump, independent of the
  physical install.
- Chunk retirement: `finish_tmemory_redo_install` (`T/state.rs:2590`) runs when *all* of the transaction's
  images are installed or superseded by a newer committed image of the same object (recovery replays only the
  newest committed image per object, `undo_recovery.rs:96-110`, so a superseded older image is dead for
  recovery). Track `Arc<InstallGroup { remaining: AtomicU32, chunks }>` shared by the transaction's entries; the
  last installer runs the retirement. Linear-memory granules of the same transaction keep today's immediate
  install (RAM chains protect MVCC readers for memory; Redo + MVCC memory needs redo images published from the
  MVCC commit path, which today always publishes undo: `V/libcalls.rs:2454-2505`; step 6b).
- Abort before the LP: remove the pending head; nothing was written to the home. The durable redo image of an
  uncommitted transaction is never replayed (committed-only, `object_redo_committed`).
- Recovery: unchanged. Replays the newest committed image whose body exists (`undo_recovery.rs:84-135`); RAM
  store starts empty; baseline stamps as today.

**Install policy knob** (a thesis axis): `InstallPolicy::{AtPublish, Lazy{batch}}`. `AtPublish` installs in the
committing thread as soon as the watermark allows; `Lazy` leaves it to `advance()` calls from
`finish_snapshot`/maintenance, which batches flushes (many images per fence).

> Note (2026-11-25): as implemented, this is not a selectable option. Production stores are built with
> `AtPublish` only (`HomeStoreConfig::new`, `T/home_versions.rs`); `InstallPolicy::Lazy` is `#[cfg(test)]`
> and only a unit test sets it (M06 6.2).

### 2.6 Commit / abort summary

| Step | Undo (A) | Redo (B) |
|---|---|---|
| prepare | pending `(c, InHome)`, previous head -> `Bytes(before)` | pending `(c, Bytes(after))` |
| durable log | undo image before home write (as today) | redo image before LP (as today) |
| home write | before LP (`write_object_home`), after the entry is visible to the store | at install, after LP, when watermark allows |
| LP | commit record published | commit record published |
| after LP | `advance_object`: drop unneeded `Bytes`; retire undo chunk (as today) | `try_install`; retire redo chunk when its group is installed |
| abort pre-LP | restore home, then flip entry | drop pending head |
| crash | undo rollback from log | replay newest committed image |

---------------------------------------------------------------------------------------

## 3. Delayed install and the MVCC watermark

- `min_pin` is the MVCC oldest snapshot or `visible_timestamp` when none (`T/mvcc/coordinator.rs:221-229`),
  min'ed with the E pin.
- Redo install gate for version `v` (stamp `t`): `committed(v) && min_pin >= t && !e_blocked(object)`.
  `e_blocked` is true while an E pin exists and the marker has not yet finished reading that object. v1: block
  *all* installs of ids that existed at E until the pin is released (simple, bounded by the uninstalled-bytes
  budget below). v2 optimisation: a per-object "E-scanned" bitmap lets the installer proceed for objects the
  marker has already read (ParallelSnapshot tracks per-object completion in `T/state/parallel_snapshot.rs:240-411`).
- **Budget / back-pressure.** If `held_bytes > cap` (config), a Redo committer waits for `advance()` or the
  transaction fails with a retryable error; an Undo committer cannot fail after the home write, so back-pressure
  for Undo applies at `prepare`. The cap is a thesis counter, not a correctness feature.
- Exclusive tail: `InPlaceCompact` (`T/state.rs:7637-7680`) needs the store empty. It runs after `Finalized`, so the
  pin is released first, `advance_all` installs every Redo image, and Undo pre-images drop. The full rebase
  (`gc_admission_mvcc.rs`) drops Undo pre-images too (`DRAINED_AT_FULL_REBASE`); Redo images are installed
  by the GC call's own drain after collection (`store/gc.rs`), since installing needs a Store sink.

---------------------------------------------------------------------------------------

## 4. Collector integration (C)

### 4.1 E view
`RetainedGraphView` (`T/retained_view.rs:68`) keeps metadata (`inventory`, `layouts`) plus an `Arc` to the live
mapped region and reads bodies lazily in `describe`, `prepare_object` (`:369`) and `edge_at` (`:514`), which end in
`RetainedRecordFrame::read/trace_slot` over `mapped_value` (`T/object_heap.rs:1648-1734`, per
`parallel-snapshot-in-place.md` section 1). That is why it is unsafe for in-place homes today.
Change: the view holds `Option<Arc<HomeVersionStore>>` and a pin `E`. For each object access:

```
bytes = store.read_bytes(id, Stamp::E)      // Some(Arc<[u8]>) if the E version is not the home
if let Some(bytes) = bytes { RetainedRecordFrame::from_bytes(bytes) } else { today's mapped read }
```
with the seqlock re-check of 2.4 around the mapped read. `RetainedRecordFrame` gets an in-memory source
variant (judgement item; the mapped source is a trait object, so this is an additional `MappedRegionSource`-like
adapter, not a new decoder).

- **Undo**: the pre-image of the first post-E commit is exactly the state at E. With one pin the chain holds at
  most one `Bytes` per object (the retention rule drops the rest), so the store behaves as the copy-on-first-write
  "EHomeOverlay" of `parallel-snapshot-in-place.md` section 4, with no extra structure.
- **Redo**: while the E pin is active, installs of E-existing objects are blocked (3), so the home *is* the E
  version; the marker reads the home (and the seqlock check is a no-op because nothing writes it). The chain
  heads `Bytes(afterN)` are post-E and invisible to `Stamp::E`.

### 4.2 PostE and Keep(F)
`Keep(F) = Marked(E) ∪ PostE`, `PostE = {ids whose F record version differs from E, or absent in E}`
(`T/state/retained_closing/preparation.rs` `DeltaCursor`, `T/state/retained_closing/delta.rs:21-70`; manual
03 3.4.5). In-place updates do not change record versions (`home_version` is constant,
`T/object_table.rs:157`), so **PostE is unchanged and still sufficient**: anything reachable at F is reachable at
E (marked, because the marker saw the faithful E version) or created/promoted after E (new record, so in the delta
by version, and `id >= birth_frontier` for fresh ids, `T/state.rs:7584-7586`). This relies on the marker being a
faithful snapshot, which is what 4.1 enforces and what the TLA+ control `bad_marker_reads_home_undo` tests. The
conservative Zero-parity superset (also keep updated E-garbage) is available from the store: its chain ids since E
(`store.touched_since(E)`), cost one set; I recommend *not* doing it unless a model run says it is needed.

### 4.3 Admission, copying, recovery
- ParallelSnapshot / RetainedGraph for Undo/Redo: `ALLOWED_COLLECTORS` (Q4 row 4). `interleave_transactions`
  under in-place requires a version store (new rule in `T/collector.rs:141-170` `validate_gc`).
- Copying stays exclusive: Q4 rows 5, 10.
- **MVCC barrier** (Q4 row 8): slices must not need "no active snapshots". Design: `GcAdmissionMode::RetainedTrace`
  and `RetainedPreparation` in MVCC builds take a *trace barrier* that only registers the E pin and blocks the
  full rebase; the existing `begin_gc_barrier` (`coordinator.rs:198`) stays for full-admission calls. The E pin is
  registered with the coordinator as a snapshot-like pin that `begin_gc_barrier` does not count as an active
  snapshot (otherwise closing could never rebase). Handoff/closing runs after the pin is released.
- **Recovery** (`T/state.rs:6251-6300`): an unfinished interleaved cycle over in-place homes is abandoned and
  recaptured (nothing was reclaimed before the F seal, so this loses time, not data). "E complete, before F seal"
  is fine: marks are durable and only versions are read. Counter: `gc_progress_lost_on_crash`.
  This also resolves the RetainedGraph durable-E question without retaining undo logs.

---------------------------------------------------------------------------------------

## 5. Cost counters (all in `HomeStoreCounters`, exposed through the existing benchmark report path
`T/benchmark/`)

| Counter | Meaning |
|---|---|
| `preimage_bytes_held` / `_peak` | sum of `Bytes` lengths (Undo pre-images, Redo uninstalled images) |
| `preimage_entries_peak`, `chains_resident` | memory scale |
| `preimage_registered`, `preimage_dropped`, `preimage_dropped_at_publish` | share dropped immediately (no pin) |
| `old_read_walks` / `old_read_chain_len_sum` / `_max` | chain length walked per old read |
| `old_read_decode_bytes`, `old_read_ns` | decode cost of old reads |
| `current_read_store_probes`, `fast_path_hits` | cost added to the current read |
| `generation_retries` | seqlock retries (reader/writer overlap) |
| `install_delay_ns` histogram (publish -> install), `installs_blocked_by_snapshot`, `installs_blocked_by_gc_pin` | Redo B |
| `installs_batched`, `install_flushes` | Lazy policy effect |
| `redo_log_blocks_retained_peak`, `redo_chunk_retire_delay_ns` | log retention |
| `undo_chunk_retire_delay_ns` | unchanged lifetime, confirms no regression |
| `gc_e_overlay_hits`, `gc_e_home_reads`, `gc_e_seqlock_retries` | C |
| `gc_installs_blocked_objects`, `gc_pin_duration_ns` | C cost of delaying installs |
| `gc_progress_lost_on_crash` | abandon + recapture |
| `txn_aborts_due_to_cap`, `backpressure_wait_ns` | budget |
| `trace_barrier_wait_ns` | MVCC trace barrier cost |

Baselines to report against: Zero (+ MVCC) for the same workloads, and Undo/Redo without the store (store is
empty, only the fast-path load remains).

---------------------------------------------------------------------------------------

## 6. TLA+ model plan

New directories under `tests/transaction_gc_tla/`, each with the usual layout (`*.tla`, `safe.cfg`, `bad_*.cfg`,
`witness_*.cfg`, `check.py` copying `certification_shards/check.py` expected-result convention, `evidence/`,
`README.md` stating non-claims).

### 6.1 `inplace_version_store/InPlaceVersions.tla`
Constants: `Scheme in {Undo, Redo}`, 1-2 objects, 2-3 writers (commit ordered by object lock), 1-2 readers that
`Begin` (pin = visible stamp) and `Read`, `Install`/`Drop` actions, `Crash`+`Recover`.
State: durable `home[o]`, `log` (undo images / redo images with committed flag), RAM `chain[o]` (entries with
stamp, body-or-InHome, committed/pending/aborted), `visible`, `pins`.
Actions mirror 2.5: `Prepare`, `HomeWrite` (Undo: after entry visible; Redo: only in `Install`), `Publish`,
`Abort`(restore then flip), `ReaderBegin/Read/End`, `Advance` (drop/install), `Crash`, `Recover` (rollback
uncommitted undo, replay newest committed redo, clear RAM).

Invariants:
- `SnapshotRead`: every completed `Read(o, s)` returns the value of the newest commit with stamp <= s.
- `NoEarlyDrop`: for every active pin `p` and object `o` the version at `p` is reconstructible from `chain[o] + home[o]`.
- `NoEarlyInstall`: `Install(v)` only when `min_pin >= stamp(v)`.
- `HomeNeverTornForReaders`: a reader never reads `home[o]` while a writer is mid-overwrite for a version the reader
  must not see (entry registered before overwrite).
- `RecoveryCommitted`: after `Recover`, `home` equals the state of exactly the committed transactions (Undo: no
  uncommitted write survives; Redo: every committed image is applied).
- `RedoRetentionSound`: a redo chunk is retired only if all its images are installed or superseded by a durable
  newer committed image.
- `AbortRestores`: after abort, home equals the pre-transaction value before the entry is flipped.

Negative controls (each must violate exactly the named invariant):
- `bad_drop_early`: drop a pre-image while a pin older than the writer exists -> `NoEarlyDrop`/`SnapshotRead`.
- `bad_install_early`: Redo installs while `min_pin < stamp` -> `NoEarlyInstall`.
- `bad_read_home_old`: old snapshot reads the home -> `SnapshotRead`.
- `bad_entry_after_write`: Undo registers the entry after the home write -> `HomeNeverTornForReaders`.
- `bad_abort_flip_first`: flip the entry before restoring the home -> `AbortRestores`.
- `bad_retire_before_install`: Redo retires the chunk before install + crash -> `RecoveryCommitted`.
- `bad_pending_as_old`: treat a pending head as `stamp 0` (visible) -> `SnapshotRead`.
- `bad_recovery_keeps_ram`: recovery keeps pre-crash chains -> `RecoveryCommitted`.

Witnesses (reachability, `NoWitness` invariants expected to be violated): old reader served from `Bytes`;
install delayed then performed after the last old reader ends; Undo drop at publish with no readers; crash after
the LP but before Redo install and recovery replays; a chain of length >= 3 walked.

### 6.2 `inplace_gc_view/InPlaceGcView.tla`
Model: heap of objects with pointers, mutator committing pointer moves in place, marker with E pin, closing with
Keep = Marked ∪ PostE, reclaim only after closing. `Scheme in {Undo, Redo}`; marker reads `ReadE(o)` per 4.1.
Invariants: `NoLiveReclaimed` (every object reachable in the final state is retained), `MarkerSeesE` (each marker
read equals the E value), `PinReleasedBeforeCompact` (compaction only with empty store), `NoInstallWhilePinned`
(Redo, E-existing objects), `RecoveryAbandonsE` (a crash during marking restarts E).
Controls: `bad_marker_reads_home_undo` (lost-object race), `bad_no_poste` (new objects not kept), `bad_install_during_pin`
(Redo), `bad_pin_release_early` (drop overlay while the marker still needs it), `bad_resume_e_after_crash`
(recovery resumes E over mutated homes), `bad_compact_with_store` (compaction with uninstalled images).
Witnesses: marker hits overlay; marker reads home; a post-E object survives only through PostE.

Both models: exhaustive TLC, state counts in `evidence/`, run from the Selene server only for cargo; TLC
runs locally (memory note "TLA+ model checking runs locally").

---------------------------------------------------------------------------------------

## 7. Ordered implementation plan

Rule: every commit builds and passes its tests in default, `offset`, `mvcc`, `offset+mvcc`, `undo`, `redo`,
`undo+mvcc`, `redo+mvcc`. Until step 6 the two `+mvcc` in-place builds still compile and are rejected at runtime
by `validate_components` (they compile today: `V/libcalls.rs` gates the single-version commit by
`not(mvcc)`, and the MVCC commit ignores home updates; step 0-5 do not change that). Use
`scripts/transaction-component-modules-check.py` and `scripts/transaction-gc-tlc` style runners on the
test server (memory: build/test/bench on Selene).

| # | Commit | Kind | Tests added |
|---|---|---|---|
| 0 | Move `VersionChain` and `Version` to ungated `T/version_chain.rs`; re-export from `mvcc` | mechanical | existing `version_chain` tests move with it |
| 1 | `LoggingScheme`: add `VERSION_STORE: VersionStoreKind {None, PreImage, DelayedInstall}` and `ALLOWED_COLLECTORS`; keep `REQUIRED_COLLECTOR` as a deprecated alias until step 4; `collector.rs` default unchanged; `validate_in_place_components` unchanged behaviour | mechanical | `logging/tests.rs` assertions mirrored |
| 2 | `T/home_versions.rs`: store, `HomeBody`, shards, `PinSet` trait, counters, `read/register/advance/install` over an injected `HomeIo` trait (so it is unit-testable without storage); `decode_record_bytes`; compiled only for Undo/Redo builds | **judgement** | unit tests: chain rules for both directions, prune = drop/install, seqlock, concurrent reader/writer stress (loom-free, thread-based), counters |
| 3 | Own it in `TransactionRegionRuntime`; wire non-MVCC Undo: `write_object_home` registers the pre-image, publish stamps via `home_clock`, `advance_object` drops it; abort restores then flips. Store is empty without pins, so behaviour is unchanged | **judgement** | `in_place_home_tests.rs` variants; crash tests `restart_undo_tests.rs` unchanged and green; counter tests |
| 4 | GC pin API in `GcCoordinationState`; `RetainedGraphView` reads E through the store; `ALLOWED_COLLECTORS` admits ParallelSnapshot/RetainedGraph for Undo; recovery abandons unfinished interleaved cycles; `validate_gc` rule for interleave | **judgement** | un-ignore/adapt `T/state/retained_closing/tests.rs:93`; `durable_gc_integration_tests.rs` in-place variants; lost-object race test (mutator moves B under a running marker) |
| 5 | Redo delayed install: register at prepare, `try_install` after LP, `InstallGroup` retirement, E-pin block; `ALLOWED_COLLECTORS` for Redo | **judgement** | redo crash matrix (crash before install, mid-install, after install), `optane_home_recovery_tests.rs` variants, install-delay counter test |
| 6a | Undo + MVCC: relax rule 1 for `PreImage`; `prepare_mvcc_object_payload_publications` -> home updates for mapped objects; MVCC terminal commit gets `install_mvcc_home_values` + rollback; `read_object_request`/`select_object_for_table` use the store for in-place ids; `latest_committed_timestamp(Object)`; `finish_snapshot` advances the store | **judgement (largest)** | the MVCC unit suites (`tests.rs:443-1181`) run against Undo; `SerializableMvccModel` schedules (`mvcc/model.rs`) driven with in-place homes; fault-injection points (`MvccCommitFaultPoint`) at the new step |
| 6b | Redo + MVCC: same for `DelayedInstall`; MVCC commit publishes redo images for linear memory as well; install gate from coordinator horizon | **judgement** | as 6a plus the "install waits for the oldest snapshot" and "install after the last old reader ends" tests |
| 7 | GC admission under MVCC: trace barrier, E pin not counted as an active snapshot, rebase drains the store; table-borrow protocol under in-place (R3) | **judgement** | `mvcc_gc_policy_*` (`tests.rs:666-1181`) in-place variants; starvation test (long snapshot does not block marking slices) |
| 8 | Counters wired into `T/benchmark/`, report columns, runner flags (`--home-store {off,on}`, `--install-policy`, `--home-cap`) | mechanical | benchmark smoke test |
| 9 | Docs: update manuals 01 (1.8 combination rules), 02 (Undo/Redo sequences), 03 (3.2.5, 3.4.8, 3.9), `inplace-mvcc-gc` evidence section | mechanical | none |
| T | TLA+ models 6.1 and 6.2, runnable independently; **write them before steps 3 and 5**, since they decide the abort order and the E-block rule | **judgement** | `check.py` + `evidence/` |

Commit-ordering notes: step 3 and 5 must not change behaviour when no pin exists (so default suites stay green);
step 6 is the first step that flips the `validate_components` decision for MVCC.

Tests to add overall: (1) store unit tests; (2) per-scheme crash matrices (before/after LP, mid-install); (3)
old-reader tests (snapshot older than 1, 2, 5 commits; pending writer; abort); (4) concurrent stress (readers vs
Undo writer, torn-read detector with a checksummed record); (5) GC race tests (mutator moves a pointer under a
paused marker, then resumes) for Undo and Redo, with and without MVCC; (6) memory-bound tests (cap, back-pressure);
(7) recovery tests (E abandon, mid-closing crash); (8) `logging/tests.rs` matrix; (9) property test: random
schedules against `SerializableMvccModel`.

---------------------------------------------------------------------------------------

## 8. Risks

- **R1. Thesis code freeze.** Memory note "Thesis code freeze: Nov 2026: no new features". Today is 2026-11-18. This
  is a new feature set; flag it with the user before step 3 (the request says they decided; this is only a
  reminder).
- **R2. Reader/writer race on the home.** The seqlock + "entry before write" protocol is the correctness core.
  Mitigation: TLA+ first, torn-read stress test with checksummed records.
- **R3. Borrowed table records** (`borrow_current_table_record`, `T/object_heap.rs:465`, `T/state/table_mutator.rs:399-440`)
  alias the mapped home outside any lock, relying on lock-based CC today. Under MVCC reads that do not enter CC, or
  under GC marking, a borrower can see an overwrite. Needs the shard read lock for the borrow's lifetime or a
  fallback to copying when `chains` has the id. Not read in full; verify before step 6.
- **R4. MVCC trace barrier / starvation** (Q4 row 8). A long snapshot blocks every GC slice today. Fixing it
  changes `GcAdmissionMode` handling in `gc_admission_mvcc.rs`; subtle with `RetainedPreparation`.
- **R5. Memory growth.** Undo with a long snapshot holds `Bytes` per overwritten object (full records, no
  delta); Redo with an E pin holds *every* updated object during marking. Counters + cap + back-pressure.
  Redo + E pin may be the worst-case cost in the thesis; the per-object E-scanned bitmap (3, v2) is the
  mitigation.
- **R6. Certification interplay.** `latest_committed_timestamp` must see in-place commits; missing it silently
  breaks first-committer-wins. Covered by running the MVCC model suite on in-place homes (step 6a).
- **R7. Redo log retention.** Delayed install extends chunk lifetime; the "no outstanding retirement" log-block
  guard (`T/state.rs:2837-2870`) may hold blocks for the whole cycle. Counter `redo_log_blocks_retained_peak`.
- **R8. Redo + MVCC linear memory.** The MVCC commit always writes undo for memory (`V/libcalls.rs:2454`). Redo
  schemes must publish redo images for memory there (step 6b); recovery `object_redo_committed` vs
  `redo_committed` separation already exists (`undo_recovery.rs:73-78`).
- **R9. RetainedGraph resume.** RAM-only means a crash mid-marking loses E progress for RetainedGraph. Accepted;
  document it. Durable retention remains available as the 5-6 week extension.
- **R10. Per-object lock vs timestamp order.** Entries are appended in lock order; MVCC stamps are assigned at
  publish. Per-object commit order must equal stamp order. Holds because the certification permit is held through
  publish (`V/libcalls.rs:2099-2106`); assert it in the store (debug `ensure!(stamp > previous)`). Optimistic /
  timestamp CC stay rejected (Q4 row 3) until this is shown.
- **R11. Global `domains` mutex.** Reads under it call `current()` for chain-less ids
  (`T/mvcc/domains.rs:466`); the new store avoids it for in-place ids, but `latest_committed_timestamp` and
  baseline still touch it. Scalability numbers will be pessimistic vs Zero until sharded (not in scope).

---------------------------------------------------------------------------------------

## 9. Effort estimate

Single engineer, with TLA+ done by the same person. Includes tests and benchmarks, excludes thesis writing.

| Part | Weeks |
|---|---|
| TLA+ models (6.1, 6.2) with controls and witnesses | 1.0 |
| Steps 0-2 (move, trait constants, store + unit tests) | 1.0 |
| Step 3 (Undo non-MVCC wiring, abort order, stress) | 0.75 |
| Step 4 (E view, pin, recovery abandon, collectors for Undo) | 1.25 |
| Step 5 (Redo delayed install, retention, collectors for Redo) | 1.25 |
| Steps 6a + 6b (MVCC commit integration, borrowed-table path, certification) | 2.0 |
| Step 7 (trace barrier, rebase drain) | 0.75 |
| Steps 8-9 (counters, benchmark, docs) | 0.75 |
| **Total** | **~8.5 weeks (range 7-10)** |

For comparison: Undo-only retained undo images (`undo-incremental-gc-design.md`) was 5-6 weeks and covered neither Redo
nor MVCC. Cheapest useful subset: 0-3 + 6a (Undo + MVCC without GC) is about 4 weeks; C for Undo alone (0-4 +
TLA+) is about 4.5 weeks.

## Correction from model checking (2026-11-19)

Section 4.1 claimed that under Redo the marker may read the home because installs of
E-existing objects are blocked while the E pin is held. That is wrong for an image committed
before E but not yet installed (installs are lazy and may be held back by an MVCC pin): the
pre-E image belongs to the E version but is not in the home when the pin is taken. The marker
must always read through `read_bytes(id, E)`, under Undo and Redo alike. Draining all pre-E
installs at capture is not an alternative, because an MVCC pin can prevent the drain.
Checked by `tests/transaction_gc_tla/inplace_gc_view` control `bad_redo_marker_reads_home`.
Further rules the models fixed: the newest committed entry is always retained; Undo must
register the entry before the home write; the Redo home write and chain-head flip are one
atomic step.

## Step 5 notes: Redo delayed install (2026-11-19)

Implemented as described in 2.5 and 3, with these decisions where the design left a choice or the
code disagreed:

- **Install writer.** A closure-taking store API (`publish_object_with`, `advance_object_with`,
  `advance_all_with`, `drain_after_unpin_with`), not an installed `HomeWriter`. The durable overwrite
  (identity check, write, flush, fence) exists only on a Store's own `TxDurableLog`, and a Store is
  the only thing that owns a sink. The shard write lock is held across one record write plus flush.
  The region runtime cannot install: a GC pin is released from `TransactionRegionRuntime` methods,
  which have no sink. For Redo the release only sets `install_service`; the next Store call that
  owns a sink (`TransactionState::service_home_installs`: the end of every `transaction_persistent_gc`
  call, the compaction step, every Redo commit) drains. The write goes through
  `TxDurableLog::overwrite_object_home`, outside a publication binding (the commit point is already
  durable; the write validates the record identity itself).
- **Reads.** Every mapped read of an object record funnels through `ObjectHeap::with_record_range`.
  Under Redo the heap holds the region's store and first asks for a committed-but-uninstalled image
  of the record's object (`current_uninstalled_image`, one relaxed load when the store has no chain).
  `borrow_current_record` (the table fast path, R3) refuses while such an image exists, so the owned
  read copies it from the store. The lock-free table path stays correct because the commit bumps the
  object read witness after publishing, and a borrow is only granted when the home is current.
- **Retirement.** `InstallGroup` retirement may complete in another Store's call (a GC drain), but
  chunk retirement needs the owner's stream, lease and sink. The last installer only completes the
  group; the owner retires at its next `poll_redo_retirements` (every Redo commit, every GC call).
  A Store that never polls again leaves the chunks to recovery, which replays only the newest
  committed image per object. `redo_groups_retained` gates `image_chunks_outstanding`, so no log block
  is retired while a delayed install is outstanding (R7). Counters: `redo_groups_retained(_peak)`,
  `redo_log_blocks_retained_peak`, `install_delay_ns`, `install_delay_samples`.
- **Correction to the model's schedule (non-MVCC).** With a single E pin and no MVCC snapshots, a
  committed image can only be uninstalled at E if an earlier pin (or a failed drain) held it. The
  tests build that state with an earlier pin and a partial install; a marker that reads the homes
  then loses the object, one that reads through the store does not.

## Step 6a notes: Undo + MVCC (2026-11-19)

Implemented as 2.4/2.5 describe, with these decisions where the design left a choice or the
code disagreed:

- **Admission.** Rule 1 of `validate_in_place_components` admits MVCC iff
  `VERSION_STORE == PreImage`. Redo + MVCC stays rejected (6b). Object-table addressing and the
  rejection of `OptimisticValidation`/`TimestampOrdering` stay (R10 is shown only for the
  lock-based policies, which hold write ownership until the certification permit is released
  after publish).
- **Two version sources per object.** The design assumed the store owns every in-place id. It does
  not: the MVCC domains also hold an in-place object's out-of-place versions (its creation, and any
  version a commit publishes as a new record, which every commit that also promotes objects in
  place does). A snapshot read therefore takes the newest visible entry of the store chain and the
  domains chain, the store winning a tie (`mvcc/in_place.rs`). Once an object has a store chain,
  an out-of-place publication of it is registered in the store exactly like an in-place write
  (`before` = the current record; the pending `InHome` head is moved to the installed new record
  before the commit is stamped, `relocate_home`), so the store head is always the newest version.
  A new domains chain's baseline entry is stamped `max(coordinator baseline, store newest)`.
  (Correction 2026-11-19: the first version froze the store head into `Bytes` instead; the
  `InPlaceMvcc.tla` model found that a frozen head survives a full rebase, that the domains
  baseline could hide an older store entry, and that the GC marker read the frozen head. The two
  rules above are its model-checked fix, `safe_mvcc_register_oop`.) Rebase validation skips the
  stale domains value of in-place ids (`MvccExpectedObjectState::InPlace`).
- **Baseline stamp.** `register_pre_image_at` stamps a new chain's baseline entry with the
  object's newest committed stamp from the domains chain, the store and the coordinator baseline,
  so a snapshot older than the object's creation finds no version.
- **Reads take the domains lock** (R11 unchanged). Every MVCC registration happens under it (in the
  prepare guard), so a reader that finds `InHome` (or no chain) under the lock cannot overlap a home
  write; the seqlock retry of 2.4 is not needed for MVCC readers. The abort flip happens after the
  restore and without the lock, which is safe because the pending head keeps readers on the
  pre-image until then. The full-rebase drain's error fails the GC admission.
- **Snapshot pin and lock order.** The store reads the coordinator's *published* horizon (an
  atomic the coordinator republishes under its mutex), not `pruning_horizon()`. With
  `coordinator -> domains` (rebase, quiescent observation) and `domains -> shard` (prepare, reads),
  a shard-to-coordinator edge would close a cycle. Order:
  `gc_state -> coordinator -> domains -> store shard -> GC pin registry`. The horizon only grows
  between recoveries, so a stale load keeps more versions, never fewer.
- **Commit hooks.** Prepare: `MvccPrepareGuard::register_in_place_homes`. Before the commit point,
  after the publications: `install_mvcc_home_values` (undo images, then home writes; fault points
  `AfterHomeImageLogged`, `AfterHomeInstall`). After the record is stamped:
  `publish_mvcc_homes`. After the commit point and the publication installs:
  `note_mvcc_home_versions` (first moves out-of-place entries to their new record). Rollback (first in
  `rollback_mvcc_current_values`): restore, flip, then the caller removes the domains versions. An
  attempted commit point with an unknown outcome is never rolled back (quarantine; recovery resets
  the store).
- **Borrowed records (R3).** Under Undo + MVCC `mapped_home_is_current` refuses every mapped
  borrow while the store is attached: MVCC reads take no lock and keep no read witness, so a cached
  borrow could see a later in-place overwrite. The table path falls back to the owned read.
- **Retention.** `finish_snapshot` advances up to 64 objects (one atomic load when nothing is held).
  The committer's own snapshot is still registered when it publishes, so with no other reader its
  pre-image drops when that snapshot ends, not at publish (`preimage_dropped_at_publish` stays 0
  under MVCC). Collapsed chains stay resident for certification (R6) until a full rebase, or a GC
  unpin drain releases those whose stamp is at or below the horizon and that have no domains chain.
- **GC.** Under MVCC the E pin's stamp is the coordinator's visible timestamp (commits are stamped
  by the coordinator, not the store clock). The MVCC GC barrier still requires no snapshot and no
  pending commit for every slice (step 7).
- **Model.** `InPlaceVersions.tla` has one version source per object; `InPlaceMvcc.tla` models
  the two sources, the registration of out-of-place versions and the domains baseline rule. The
  Rust model test drives `SerializableMvccModel` schedules through the in-place commit sequence.
- **Two-source model.** `tests/transaction_gc_tla/inplace_version_store/InPlaceMvcc.tla` models
  both sources, the read composition, the freeze and baseline-stamp rules, certification, release,
  the full rebase and crash recovery. It finds three violations of these rules: a frozen head
  survives a full rebase and is read once the domains are cleared; a new domains chain's baseline
  entry (stamped with the coordinator baseline) can beat an older store entry that survived a
  rebase; and the GC marker's E read through the store alone returns a frozen head. The model
  passes with an out-of-place publication of a store-chained object registered in the store like
  an in-place write, plus a domains baseline stamped `max(baseline, store newest)`; see its README.
  Both are implemented (`in_place_mvcc_tests` replays each finding's trace).

## Step 6b rules (Redo + MVCC, model-checked before implementation)

Checked by `tests/transaction_gc_tla/inplace_version_store/InPlaceMvccRedo.tla` (README, "Redo + MVCC").
Each rule names where it hooks in; each has a negative control in that model.

1. **Reads.** `InPlaceStore::select` (`mvcc/in_place.rs`) unchanged, enabled for Redo (the
   `transaction-logging-undo` gates in `mvcc/domains.rs` `read_object_request`,
   `select_object_for_table`, `latest_committed_timestamp`, `MvccPrepareGuard`). A committed
   `Bytes` entry above the newest `InHome` is an uninstalled image and is answered as `Bytes`.
2. **In-place registration.** `register_after_image_at(commit, id, home, after, group,
   predecessor)` in `MvccPrepareGuard` under the domains lock; a new chain's base entry is
   `(max(domains newest, store newest, coordinator baseline), InHome)`, not the store baseline.
3. **Out-of-place registration** of a store-chained object (6a's `FixRegisterOop`), same lock: the
   newest committed `InHome` entry becomes `Bytes(current record)`, and `(commit, InHome)` is pushed
   with the new `HomeLoc`. Images left below it stay readable but are never installed. Abort removes
   the pending entry and flips the frozen entry back to `InHome`, not the head
   (`abort_pre_image_locked` flips the head, which can be an uninstalled image).
4. **Domains baseline** (6a's `FixDomainBaseline`): a new domains chain's baseline entry is stamped
   `max(coordinator baseline, store newest)` and holds the newest committed version (the store's
   uninstalled image if there is one), in `prepare_object`.
5. **Install** (`install_images`, unchanged): target the newest committed image above the newest
   `InHome` with stamp `<= min(published snapshot horizon, min GC pin)`; write and flip in one step;
   older images are superseded. Sound with a snapshot pinned at an intermediate version.
   `advance_in_place` (snapshot finish) has no sink under Redo: it must set `install_service`, and
   the next Store call with a sink installs (`advance_all_with`).
6. **Retention.** In `DelayedInstall` mode `advance_inner` also applies the `prune_pre_images` rule
   below the newest committed `InHome`. Releases use the MVCC-limited predicate
   (`release_collapsed_in_place_chains`: stamp `<=` coordinator horizon, no domains chain), also
   after a GC unpin: `drain_after_unpin_with`'s unconditional `release_collapsed_chains` is wrong
   under MVCC.
7. **Certification.** `latest_committed_timestamp` takes the store's `latest_committed_stamp`, which
   counts uninstalled images.
8. **GC marker.** `read_e_through_store` reads uninstalled pre-E images through `read_bytes(id, E)`;
   on `NotVisible` it reads the mapped E record instead of failing (the chain started after E for a
   record E's version is not in, or over an unchanged record). This also applies to Undo + MVCC.
9. **Recovery and retirement.** Replay only the newest committed image whose record is still the
   object's record (identity: `HomeLoc`, logical id, home version); an image older than an
   out-of-place version is dead. Its `InstallGroup` is retired as superseded at that publication or
   when the entry is pruned, so `redo_groups_retained` does not hold its log blocks forever.

## Step 7 rules (GC trace barrier under MVCC)

From `tests/transaction_gc_tla/inplace_version_store/InPlaceMvccGuard.tla` (README, "Relocation
and the marker fallback guard"):

- **No full rebase while a GC E pin is held.** A rebase moves the coordinator baseline above E;
  a chain started afterwards over E's own record is stamped above E, so the marker's E read is
  `NotVisible` for an object E contains, and the record has been overwritten in place. The
  `home_location` guard then fails the cycle, and once an out-of-place publication relocates
  the chain it passes and reads post-E bytes (a 21-state trace). Clamping the baseline to E is
  not a substitute. `with_persistent_gc_admission` (`Durable`/`Exclusive` admission) and the
  direct-moving admission rebase without looking at the pin: either skip the rebase (no rebased
  MVCC view) while `home_gc_pin` is held, or refuse the admission until `Finalized`.
- With that rule the fallback guard never fails and the fallback read is correct; relocation
  as ordered (after the commit point, before the stamp) is sound.

### GC beside open snapshots (step 7, model-checked before implementation)

Checked by `tests/transaction_gc_tla/mvcc_snapshot_gc/MvccSnapshotGc.tla` (README there;
Zero, Undo and Redo; every rule has a negative control).

**What the old barrier protected.** `begin_gc_barrier` (no open snapshot, no pending commit,
and no new snapshot or commit for the call) was taken by every GC call. Per step:

| Step | What "no snapshot" protected | What "no pending commit" protected |
|---|---|---|
| E cut (capture, recovery of a cycle from its manifest) | nothing by itself; it made every snapshot of the cycle start at or after E | E = visible stamp is the state of the durable inventory: a commit past its commit point but unstamped is in the inventory and not at E |
| marking slices, closing preparation, F seal, handoff (`Finalized`) | nothing: the marker reads the retained E view (Zero: E records; Undo/Redo: the version store pinned at E) and nothing is reclaimed before reclamation | nothing: a commit between slices is PostE; the region's user permit already keeps commits out of a GC call |
| full rebase | the history a snapshot reads (the rebase drops it) | no pending version in a chain (rebase validation) |
| reclamation (object-table cleanup, directory forgetting, whole-dead retirement, copying cleaner, control retirement) | a snapshot older than E reaches objects that are garbage at E; reclaiming them breaks its reads | covered by the snapshot rule (the committer's snapshot is open until its stamp) |
| in-place compaction | moved homes are named by the version store's chains; it needs the store drained, which needs the rebase | as rebase |
| Offset builds, reclamation | snapshot reads walk superseded physical records (direct chains), which reclamation retires | as above |

**The key question.** A snapshot older than E reads the graph as of its stamp, which can
reach objects the graph at E no longer references. A snapshot at or after E cannot: MVCC
certification validates every read and write granule against the snapshot, so a transaction
whose snapshot is older than E cannot commit a reference to an object that is garbage at E
(it reached it through an object some commit changed before E; model control
`bad_no_read_validation` shows the resurrection without read validation). So nothing has to be
added to the roots: it suffices that reclamation waits until every open snapshot is at or after
E. New snapshots always begin at the visible stamp, which is at least E, so this condition is
monotone within a cycle and is reached once the snapshots older than E end, however many newer
ones overlap.

**Rules.**

1. *Trace admission.* A durable-GC call (the paged cycle) that finds a snapshot open or a commit
   pending takes a trace admission instead of failing (`MvccCoordinator::begin_gc_admission`):
   snapshots may begin and end during the call, a commit registered before the call may
   publish, new commit registrations wait for the call, the call never rebases and hands no
   MVCC view to the policy. Quiescent calls still take the full barrier. Exclusive calls
   (synchronous collectors over the current state, compaction, volatile collection) keep it.
2. *Trace steps* (marking slices, closing preparation, F seal and handoff) run under it with no
   condition.
3. *E cut* needs no pending commit (`bad_capture_pending_{zero,undo,redo}`).
4. *Reclamation* needs every open snapshot at or after E (`bad_reclaim_ignores_snapshots`).
5. *Collected history.* A reclaimed object's MVCC history goes with it (domains chain, and its
   in-place store chain once collapsed); otherwise the next full rebase finds a chain without a
   live slot and fails (`bad_keep_collected_history`).
6. *Rebase* only with no snapshot, no pending commit and no GC E pin
   (`bad_rebase_with_snapshots`; the E-pin half is `InPlaceMvccGuard.tla`).
7. *Redo.* Before the first reclaiming step the call installs every image the pins allow; the
   images of the objects about to be collected all qualify (stamped at or before E, every
   snapshot at or after E, the E pin ended at the handoff), so none is installed into a
   reclaimed home later (`bad_reclaim_uninstalled_redo`). A failed install defers.
8. *Moving in-place homes* (in-place compaction with something to move) keeps the full barrier.
   Offset builds (`Addressing::SNAPSHOT_HISTORY_IN_RECORDS`) make reclamation wait for it too.

**Progress.** With every snapshot finite, a cycle that starts marking completes while new
snapshots keep overlapping (`live_zero`, `live_redo`); with the old barrier it does not
(`bad_old_barrier_live`, a 13-state lasso). Model results (TLC, exhaustive): `safe_zero` 11,013,405,
`safe_undo` 10,088,173, `safe_redo` 21,885,513 distinct states with every invariant;
`live_zero` 30,108 and `live_redo` 41,180 with `Progress`; every control violates its named
property (counterexample lengths 5-13 states, table in the README).

**Checkpoint.** The safe design needs no snapshot-version tracing (rule 4 replaces it), so the
implementation is small and was done; see the notes below.

### Step 7 notes: implementation (2026-11-19)

- **Interface.** `T/gc_step.rs` names the step classes (`GcStep::{Trace, Capture, Reclaim,
  Quiescent}`) and what each needs from the visibility (`GcVisibilityNeed`), with the derived
  fact `RECLAIM_NEEDS_QUIESCENCE = MULTIVERSION && Addressing::SNAPSHOT_HISTORY_IN_RECORDS`
  (new addressing fact, enum mirror and const asserts as for `MUTABLE_HOMES`).
  `Visibility` gained four hooks with single-version defaults: `gc_cut_timestamp`,
  `gc_need_met`, `forget_collected_object`, `note_gc_trace_slices`. Single-version calls always
  hold the full barrier, so they never ask.
- **Admission.** `gc_admission_mvcc.rs` asks `MvccVisibility::begin_gc_admission(allow_trace)`
  (`allow_trace` for every mode but `Exclusive`); `TransactionState::gc_call_traced` tells the
  cycle which it got, and `gc_step_admits(step)` answers each step (always true under the full
  barrier). The no-rebase-under-an-E-pin rule is unchanged; a trace admission never rebases, so
  the Redo full-rebase drain does not arise; installs still run at the call's own service point,
  bounded by the snapshot horizon.
- **Steps in the cycle** (`state.rs`): an E cut (new capture, capture in progress, cycle
  recovered from its manifest) checks `Capture` before the retained-admission latch and fails
  with "MVCC commits are pending"; maintenance replay checks `Quiescent` ("MVCC snapshots are
  active"); everything after marking and the F handoff in `advance_paged_gc_cycle` checks
  `Reclaim` and stops the call with the cycle intact (a deferral, counted); the in-place
  compaction step checks `Quiescent` only when it has something to move, and returns
  "blocked" otherwise (one edit in the postmark state machine). The E stamp is recorded at the
  cut (`gc_snapshot_floor`; a cycle adopted from storage takes the stamp at its first check,
  which only waits longer).
- **Collected history.** The object-table cleanup and the directory cleanup call
  `forget_collected_object` for every collected object: the domains chain goes, the in-place
  store chain is pruned (Undo) and released when collapsed. This also fixes a latent failure of
  the post-handoff rebase under an E pin, which found chains of objects the same call collected.
- **Counters** (`MvccGcSnapshotCounters`, `MvccVisibility::gc_snapshot_counters`):
  `full_admissions`, `trace_admissions`, `trace_admissions_with_snapshots`, `trace_slices`
  (slices run under trace admissions), `steps_deferred`, `max_snapshot_age` /
  `cycle_max_snapshot_age` (visible minus oldest open snapshot, in commits, at admissions),
  `max_versions_kept_for_snapshots` (domain versions beyond each chain's newest plus in-place
  store entries a trace admission left unrebased), `collected_histories_dropped`.
- **What still waits for no snapshot.** In-place compaction that moves a home (it needs the
  version store drained, which under MVCC needs the full rebase); every reclaiming step in
  offset + MVCC builds (snapshot history lives in superseded physical records); maintenance
  replay after an uncertain failure; Exclusive calls (synchronous collectors, compaction entry
  point, volatile collection). A non-moving reclamation option removes the first; relocating
  store chains with the move would too.

## Step 6b notes: Redo + MVCC (2026-11-19)

Implemented as the nine rules above say; the model's rules are unchanged. Behaviour is routed
through the derived facts of `T/version_store.rs`, not feature combinations: setting
`DelayedInstallStore::SERVES_SNAPSHOTS = true` widened `SNAPSHOT_PINS_VERSION_STORE` (snapshot
selection, certification, rebase validation, borrow refusal, MVCC-limited releases) and
`DEFERRED_INSTALLS` (install service, `DeferredRedoRetirement`) to Redo + MVCC, and admitted it in
matrix rule 1 with no matrix edit. To make that possible the region home store, the heap overlay,
the deferred retirement and the MVCC in-place wiring now compile in every build (refactor commit
before the rules); `Visibility` gained three hooks with single-version defaults (the
store's snapshot pin, attaching the store, the release rule for collapsed chains), which replace
the `cfg(all(mvcc, undo))` branches of `home_store.rs`.

Per rule:

1. **Reads.** `InPlaceStore::select` serves both schemes. Under delayed install
   (`CURRENT_IN_STORE`) it answers every version the store holds from the store, the home's
   version too: `visible_entry_reading_home` reads the home under the shard read lock and returns
   it as `Bytes`. The current-record path a caller would otherwise take goes through the object
   heap's overlay, which returns the *newest* committed image; a commit stamped between the
   selection and that read would make its image visible to an older snapshot. Installs are the
   only home writes and need the shard write lock, so the locked read is the visible version.
   `current_uninstalled_image` (current readers only) now stops at any entry the home stands for,
   a pending out-of-place `InHome` head included, so it never returns an image of the old record
   for the new one.
2. **In-place registration.** `HomeVersionStore::register_after_image_at` (base `InHome` entry
   stamped with the predecessor); `register_in_place_at` / `abort_in_place` dispatch on the mode,
   so `MvccPrepareGuard::register_in_place_homes` (now `&[InPlaceRegistration]` plus the
   transaction's `InstallGroup`) is scheme-agnostic. The predecessor is
   `max(domains newest, store newest, coordinator baseline)`, as in 6a.
3. **Out-of-place registration.** `register_out_of_place_at` freezes the newest committed
   `InHome` entry; under delayed install its bytes are read from the home under the shard lock
   (the caller's `current_home_record` goes through the overlay and would be the newest image).
   The chain records `(registering commit, frozen entry's commit)`; `abort_out_of_place` flips that
   entry, not the head. Undo keeps 6a's `register_pre_image_at`/`abort_pre_image` (the frozen
   entry is the head).
4. **Domains baseline.** Unchanged code (`object_baseline`); the predecessor value the MVCC commit
   captures (`current_payload_snapshot`) goes through the overlay, so it is the uninstalled image
   when there is one.
5. **Install.** `install_images` unchanged. `MvccRuntime::advance_in_place` reads
   `CURRENT_IN_STORE` and only requests the install service (the store now owns the request flag,
   `request_install_service`), since a snapshot finish has no sink. Service points: the end of
   every transaction (`clear_active`, only when a request is pending), the MVCC commit's own
   publish step (`publish_in_home_store_installing`), every GC call, and in-place compaction.
6. **Retention.** `advance_inner` in `DelayedInstall` mode runs `prune_below_home` after the
   install (the pre-image rule at and below the newest committed `InHome` entry; entries above it
   are untouched). Every drain releases through the visibility's rule
   (`release_collapsed_home_chains`: MVCC uses `release_collapsed_in_place_chains_of`), including
   `service_home_installs`, which used the unconditional `drain_after_unpin_with` before.
7. **Certification.** `latest_committed_timestamp` was already the max over both sources; the
   store's newest committed stamp counts uninstalled images. Enabled by attaching the store.
8. **GC marker.** Already implemented in `read_e_through_store` (ba81073f58); no change. Under
   Redo + MVCC the marker reads uninstalled pre-E images as `Overlay` and the installed base as
   `Home` through the store.
9. **Recovery and retirement.** Recovery needed no change: `repair_object_homes` already skips
   an image whose object-header version is older than the selected home (an out-of-place
   publication writes a new record with a newer version), and only the newest committed image
   per object is chosen. In the store, `retire_dead_images` retires, as superseded, the install
   group of every image below a committed `InHome` entry (made dead by an out-of-place
   publication) or pruned, at the next advance of the object, which is the publication's own
   publish step. The MVCC commit retires or parks its redo chunks after that step
   (`finish_mvcc_redo_images`; memory-only commits retire at once).

**R8, linear memory.** The MVCC commit logs the logging scheme's image for linear memory
(`LoggingScheme::prepare_tmemory_image`, new `prepare_tmemory_image_within_capacity` for a granule
beyond the old size, `publish_tmemory_image`): Zero and Undo log the same undo image as before.
Under Redo a durable memory logs its after-image before the commit point and is not installed
there; `force_complete_mvcc_commit` installs it after the commit point and before the record is
stamped (MVCC readers read memory from the domains chain, which exists from prepare). A volatile
memory is installed before the commit point as before. Memory redo chunks share the commit's
retirement with its object images.

**Deviations from the model and choices it left open.**

- *Full-rebase drain.* The model lets drains be skipped. The 6a drain at the full rebase
  (`gc_admission_mvcc.rs`, owned by another agent) stays Undo-only: under delayed install it
  needs a sink. `MvccRuntime::drain_in_place` under Redo only requests the install service, and
  the drain plus the MVCC-limited release run at the end of the same GC call (`store/gc.rs`) and
  before in-place compaction (`state.rs`), where the request is made unconditionally.
- *Install timing.* The model's `Install` is enabled as soon as the pins allow; the code installs
  at the next service point. A Store that ends a transaction is one, so installs lag only after a
  snapshot that is not a Store transaction (a bare `begin_snapshot` registration, as tests use)
  or a failed install, until the next Store call with a sink.
- *Step 7 interaction.* Merged with "no full rebase while a GC E pin is held" (9e9c2f48e6): under
  a pin the full admission skips the rebase, so the domains keep their chains and the
  MVCC-limited release keeps every chain with a domains chain; nothing in 6b depends on the
  rebase having run.
- *Dead groups* are not modelled (`InstallGroup`s are a non-claim of the model); retiring them
  at the out-of-place publication follows the README's note.
- *Counters vs. model actions.* None.

**Counters** (`HomeStoreCounters`, so they reach benchmark reports through
`home_store_counters`): `installs_deferred_by_snapshot` (images an install pass left
uninstalled because a snapshot older than their stamp was active, once per image),
`images_superseded_uninstalled` (left the store without an install: superseded, pruned, or dead
after an out-of-place publication), `images_dead_after_out_of_place`, `snapshot_reads_from_store`
(MVCC snapshot reads answered from the store's bytes), `snapshot_home_reads` (of those, Redo
reads of the installed base under the shard lock). Existing ones keep their meaning
(`installs_blocked_by_snapshot` counts blocked install passes, not images).

**Limits.**

- The MVCC GC barrier still requires no snapshot and no pending commit for every slice (step 7),
  so a long snapshot blocks marking, and under Redo it also keeps the commit images it pins out
  of their homes and their redo chunks (and image-log blocks, R7) in the log.
- Installs go through a Store's sink, so a region with no Store call after the last snapshot
  ends keeps its images uninstalled (and their redo chunks) until the next call or recovery,
  which replays them.
- The benchmark-only MVCC commit path (`state.rs`, `install_benchmark_mvcc_current_values`) still
  logs undo images for its linear memory under every scheme. (Fixed in step 8.)
- `InstallPolicy::Lazy` is not exercised under MVCC (the committer's own snapshot pins its image
  at publish, so every MVCC install already happens at a later advance).
- Redo + MVCC under persistent-offset addressing stays rejected (rule 2): in-place homes need
  object-table addressing.

## Non-moving reclamation (2026-11-19)

Undo/Redo cycles ran marking (non-moving), `WholeDead` (non-moving) and
`InPlaceCompact` (moving, one exclusive quiescent step). There was no way to
collect without moving homes. `TransactionPersistentGcConfig::reclamation`
(`TransactionGcReclamation::{Compacting, NonMoving}`, default `Compacting`)
adds one.

- **State change.** `WholeDead` ends in `Complete` for an in-place `NonMoving`
  cycle; `InPlaceCompact` never runs. Before that the cycle runs the same
  post-`Finalized` install service that `InPlaceCompact` runs
  (`service_installs_after_finalized`: request the delayed-install service,
  then `service_home_installs`), so Redo images delayed behind the E pin and
  MVCC chains left by the full rebase are drained exactly as before. The
  drained-store check (`ensure_home_versions_drained`) stays in
  `InPlaceCompact` only: it is a precondition for moving a home, and nothing
  else reads it. The Store wrapper's per-call install service is unchanged.
- **Fixed per cycle and durable.** The mode is captured at
  `start_paged_gc_capture`, kept in `RuntimePagedGc`, and written into the
  runtime context (byte 255, previously reserved zero; 0 = `Compacting`, so old
  contexts read unchanged). Recovery and the F-seal re-encoding keep it. A later
  call that passes another value continues the cycle with its own mode, the
  rule `interleave_transactions` follows. The report's `reclamation` field says
  which mode ran.
- **Matrix rule 5** (`compatibility::validate_reclamation`, per GC call): a
  `NonMoving` cycle needs every survivor-moving step to be skippable. Facts:
  logging `GC_CONTROL_CAPTURE` (Zero: the control capture is the recovery
  baseline and always runs), addressing `GC_WITNESSES_SURVIVORS` (offsets certify
  survivors in place) and `GC_MOVING_EPOCH` (offset relocation), collector
  `OFFSET_RELOCATION`. In-place schemes accept both modes; Zero + object table
  rejects `NonMoving` (its capture copies every survivor); Zero + offsets accepts
  it (already non-moving) except `RetainedGraph` under
  `transaction-gc-offset-moving`, whose moving epoch is bootstrapped before
  marking.
- **Fragmentation is the trade-off.** Mixed chunks (a live and a dead selected
  record) are never reclaimed by a `NonMoving` cycle. Each cycle reports
  `unreclaimed_mixed_chunks` and the live/dead encoded bytes in them, from the
  same chunk inventory the compactor uses (`persistent_object_chunk_inventory`,
  factored out of `compact_persistent_object_chunks_with_liveness`). A later
  `Compacting` cycle compacts them: the dead records there are not selected as
  live by any later mark, so it copies the survivors out (the chunk then
  retires unless retained metadata such as type layouts holds it, as in any
  compaction).
- **Benchmarks.** `experiments/transaction-components/gc-comparison` takes
  `--reclamation compacting|non-moving` (and `logging-undo`/`logging-redo`
  features); the in-crate measurement runner reads
  `WASMTIME_GC_MEASURE_RECLAMATION`.
- **Tests.** `in_place_gc_tests::nonmoving` (Undo and Redo builds, every
  available collector: Reference synchronous, RetainedGraph interleaved,
  ParallelSnapshot under `transaction-gc-parallel`): whole-dead chunks retired,
  `copied_objects == 0`, the root's home unchanged before and after a reopen,
  only the root marked, one mixed chunk counted, then a `Compacting` cycle
  copies the root out; a cycle keeps the mode it started with; a crash after
  the whole-dead pass recovers and the next cycle compacts.
- **With step 7.** Under a trace admission (snapshots open) a `NonMoving`
  cycle skips the install service at its end: `prepare_gc_reclaim` already
  installed what the pins allow, and open snapshots may pin the rest. So under
  Undo/Redo + MVCC a `NonMoving` cycle never needs the full barrier.

## Item D: NonMoving reclamation for Zero + object table (2026-11-20)

Until now rule 5 rejected `NonMoving` for Zero logging with object-table addressing (the
default build). This section explains why, how witnessing removes the copies, and why
recovery still finds every live object.

### What the Zero capture does today, and why it copies

A Zero object-table cycle runs `Control init -> WholeDead -> Mixed -> Control (prepare,
finalize, install) -> ControlRetire -> ForgetControl -> Complete`. The control seal is the
recovery baseline. Once it is installed, `ControlRetire` retires every log block the seal
covers: the application LPs below each stream's closed cut. It also retires every
object-data chunk below the stream's object floor unless a seal-named record or a resident
directory source lies in it (`prepare_control_retirement`, `protected`). After that, the
only durable name of a survivor whose LP is gone is the seal's carrier for it.

In table builds a carrier has one proof kind, GCRL2: a committed *physical copy*
(`expected != replacement`). The certificate format was chosen per build
(`GcCopyCertificate::MAGIC`, `SELECTED_IS_OFFSET`). So preparation
(`state/control_capture.rs`) gives every survivor still at its ordinary publication a raw
copy, a readback and a committed GCRL2 group. A survivor that already has a committed copy
reuses that certificate. The copies let `ControlRetire` retire the application chunks the
survivors came from. In effect every cycle compacts everything below the floor. Skipping
`Mixed` would still copy every ordinary survivor in the capture, and that is why rule 5
rejected `NonMoving`.

Offsets carry a second proof kind, GCIP1: a witness with
`expected == replacement == origin.initial` and no predecessor. Only the selected seal commits
it; it is never a standalone LP. `ControlRetire` protects the chunk a seal-named record lies in,
so the record stays and its chunk is not retired.

### The witness alternative

Witnessing does not depend on offsets. It needs three things:

1. **The witnessed bytes never change while a seal names them.** Zero writes every version
   out of place (`LoggingScheme::CERTIFIED_COPY_ALLOWED`; the same fact allows copying). The
   control capture runs only when `GC_CONTROL_CAPTURE` holds, which is `CERTIFIED_COPY_ALLOWED`.
2. **The seal names the record with its full identity and checksum.** The carrier holds the
   same 264-byte certificate; `expected` is the validated current record.
3. **Retirement never retires a chunk a seal-named record lies in.** This is already shared code:
   `protected` holds every carrier's `replacement` chunk and every resident source's chunk, both
   in-process and when retirement is derived again from the selected seal after a restart.

The table build lacked two things. The proof kind was fixed per build, and GCIP1 validation also
checked direct-offset framing (one region, a `PersistentDirectRef`). The change makes the proof
kind a property of each certificate, and each addressing states which kinds it can produce:

| Trait item | Object table | Offsets | Meaning |
|---|---|---|---|
| `Addressing::GC_WITNESSES_SURVIVORS` | **true** (was false) | true | The control seal can certify a survivor where it lies (GCIP1). |
| `Addressing::GC_COPIES_SURVIVORS` (new) | true | false | A compacting cycle copies survivors (mixed cleaner, control capture); GCRL2 is a proof kind of the mode. |
| `Addressing::validate_survivor_witness` (new hook, default `Ok`) | default | one region, `PersistentDirectRef` | Mode-specific framing of a witnessed record. |

- **Capture choice.** One shared function `survivor_proof::<A>(reclamation)` decides. It
  witnesses when `GC_WITNESSES_SURVIVORS && (!GC_COPIES_SURVIVORS ||
  !reclamation.moves_survivors())`; otherwise it copies. There is no cfg and no
  object-table branch: offsets always witness, the table witnesses in a `NonMoving` cycle and
  copies in a `Compacting` one.
- **Certificates.** The magic follows the proof kind (`GCRL2` for a copy, `GCIP1` for a
  witness). `validate` dispatches on the kind and admits only the kinds the selected addressing
  produces. Standalone GC-relocation LPs carry copies only, in the publisher and in both
  recovery readers of committed suffixes; a witness is committed only by the selected seal.
- **Why two facts and not one.** The object table has both proofs and offsets have only the
  witness. A single "witnesses" flag cannot say "copies when compacting". Rule 5 keeps its
  condition, `GC_CONTROL_CAPTURE && !GC_WITNESSES_SURVIVORS` rejects, and now no shipped
  addressing trips it. The second clause (the offset moving epoch) is unchanged.
- **Format.** Table seals may now contain GCIP1 frames. The seal and carrier magics are
  unchanged (GCSL0004/GCCR0004) because every old seal decodes unchanged. An older binary
  that reads a seal written by a `NonMoving` cycle fails closed on the unknown frame.

### The NonMoving Zero cycle

`Control init -> WholeDead -> Control (witnessing) -> ControlRetire -> ForgetControl ->
Complete`; `Mixed` is skipped. For each survivor, preparation does one of three things:

- the current record has a committed certificate (a GCRL2 copy, or a witness from an earlier
  `NonMoving` cycle): carry it forward unchanged (`Reuse`, ranged validation, as before);
- the current record is an ordinary publication: validate its body (the same ranged checksum
  read the copy path starts with), then witness it. No allocation, no write, no LP;
- copies are never made, so the copy batch stays empty and the witness serials cannot collide
  with copy serials.

Finalization and installation are unchanged. `ControlRetire` retires the covered log blocks
and every chunk below the floor that holds no seal-named record: dead objects, and also
superseded versions of live objects. `WholeDead` could not retire the latter, because every
physical version of a retained identity stays there. A chunk that holds a live record stays.

**A later Compacting cycle** compacts as before. `Mixed` copies the live records out of sealed
mixed chunks, with the witness serial as predecessor. The capture copies a survivor whose
current certificate is a witness: it does not reuse a witness, because a compacting capture
moves every survivor out of the application chunks. So a `Compacting` cycle after a
`NonMoving` one leaves the placement a `Compacting` cycle alone would.

### Recovery argument

Invariant W: at every instant, every live object's current record R satisfies two conditions.
(a) R is named either by a retained application LP, or by a carried certificate of the
selected seal whose `replacement` is R (possibly followed by committed GCRL2 successors). (b)
No chunk that holds an R is retired, and R's bytes match the named checksum.

| Crash point | Durable state | Why W holds |
|---|---|---|
| During `WholeDead` | some wholly dead chunks retired | They held only dead records, and every version of a live identity stays. LPs and the previous seal are untouched. |
| During preparation | nothing new: witnesses are in RAM only | The previous authority (LPs, previous seal) is intact. Unlike a copying capture, no copy group was published, so no relocation replay is needed. |
| During finalization, before the seal is selected | carrier records, unselected | Unselected carriers are ignored; the old authority holds. |
| Seal selected, before or during installation, `ControlRetire`, `ForgetControl` | new seal; some covered blocks retired | Before the seal, the `Check` phase proves the carriers name exactly the resident directory. LPs retire only when the seal covers them. Data retirement keeps every chunk a selected carrier names, and a restart derives that set from the selected seal again. |
| The next cycle | | It reuses each carried witness verbatim. Dropping one would lose the object once its LP is gone, so `Check` refuses an inventory with an unproved survivor. |

Commits never interleave with these steps: the postmark runs under the exclusive cleaner
admission (`ensure_quiescent_cleaner_admission`), as in a `Compacting` cycle. A commit after
the seal is an uncovered LP, and the next seal witnesses it.

### Fragmentation counters

The report fields are the same (`unreclaimed_mixed_chunks`, `_live_bytes`, `_dead_bytes`).
In-place builds keep counting them after `WholeDead`. A Zero `NonMoving` cycle counts them in
`ControlRetire` preparation, which already walks every resident source to protect its chunk.
A chunk counts when it is below the floor and would have been retired but is kept because it
holds a live record, and when it also holds dead bytes. Its live bytes are the resident
records in it. Its dead bytes are its used bytes minus the live bytes, which includes
superseded versions: the storage a compacting cycle would have reclaimed. This costs one map
insert per survivor on a walk that already happens, plus one chunk-header read per kept chunk.
A `Compacting` cycle does not compute it.

### Step 7 (MVCC) and ParallelSnapshot

- **Zero + object table + MVCC.** MVCC history is in RAM (`SNAPSHOT_HISTORY_IN_RECORDS` is
  false), so every postmark step is a `GcStep::Reclaim`: it waits until each open snapshot is
  at or after E (rule 4), as in a `Compacting` cycle. Zero has no `Quiescent` step, so a
  `NonMoving` Zero cycle never needs the full barrier. Witnessing reads a body the way copying
  starts. Rule 5 (collected history) is unchanged: resident cleanup still forgets each
  collected object's history.
- **ParallelSnapshot** only marks (workers over the immutable E, marks imported on the Store
  thread). The postmark is shared, so witnessing is the same for every collector.

### Cost

Per ordinary survivor, a copying capture validates the body (a read), allocates, writes the
copy, reads it back, and publishes a GCRL2 group LP. A witnessing capture only validates the
body. Both pay 264 carrier bytes in the seal, the same as a reused certificate. Carried-forward
witnesses cost what reused certificates cost. Witnessing work is therefore proportional to new
survivors, like the offset witness path, and never more than the copy path's first step.

### Model

The capture/retirement models (`scan_capture_supersession`, `scan_recovery`) abstract survivors
as a set of copied identities and retire object chunks wholesale, so neither covers a survivor
left in a chunk below the floor. `tests/transaction_gc_tla/zero_nonmoving_witness/` adds that
variant: records in chunks, two cycles, witness or copy per cycle, retirement with seal
protection, one crash anywhere, and recovery from LPs or the selected seal.

Results (TLC, exhaustive): `safe_nn`, `safe_nc`, `safe_cn` and `safe_cc` (the reclamation modes
of the two cycles) hold `LiveRecoverable`, `CarriersMatchBytes`, `NonMovingCopiesNothing`,
`CompactingMovesSurvivors` and `Progress`, at 17,246 to 579,924 distinct states. Each control
violates its named invariant:

- retirement that protects only copy destinations (`bad_no_protect`, 9-state trace);
- a dropped carried witness (`bad_drop_carried`);
- in-place homes, which shows why witnessing needs Zero's immutable records
  (`bad_mutable_homes`, `CarriersMatchBytes`);
- LP retirement before the seal (`bad_early_retire`);
- witnessing the E record instead of the resident one (`bad_stale_witness`);
- a compacting capture that reuses a witness (`bad_reuse_witness`, `CompactingMovesSurvivors`).

Three reachability witnesses show that a `NonMoving` ControlRetire frees a chunk of superseded
and dead records, that it keeps the mixed chunk, and that a crash after the seal resumes from it.
The model needed no change to the implementation plan above.

### Item D measurements (Genoa, 2026-11-20)

**Setup.** Measured on Genoa (AMD EPYC 9654, ext4 on NVMe, not tmpfs), pinned to cores 0-15, with
release test binaries built with `nightly-2026-07-03`. Base is `c5d3538062`; the candidate has
the runtime code of `9d3996e30b` (later commits change only tests and docs). Each
configuration ran 3 times, in a rotating order. Values are medians.

**In-crate runner** (`durable_gc_measurement_tests`, `WASMTIME_GC_MEASURE_RECLAMATION`,
3 rounds per case). "setup" is the first cycle, where every survivor is still at its ordinary
publication. "rounds" are later cycles after the case's mutation. Bytes are the mapping
writes and the expanded msync bytes of the GC calls. "blocks" is the number of occupied
payload blocks after the cycle; "live chunks" is the number of distinct chunks that hold a
live record.

| Case (nodes) | Cycle | base Compacting | Compacting | NonMoving |
|---|---|---|---|---|
| unchanged_heap (4096) | setup | 6.84 s, 17.2 MB written, 588 MB flushed | 7.45 s, same bytes | 6.52 s, 15.7 MB, 566 MB |
| unchanged_heap (4096) | rounds | 6.54 s, 15.7 MB, 566 MB | 6.60 s, same | 6.38 s, 15.7 MB, 566 MB |
| few_updates (4096) | rounds | 6.36 s, 192 B copied | 7.24 s (min 6.34), same bytes | 6.39 s, 0 copied |
| root_removal (4096) | rounds | 7.36 s, 82 KB copied, 6.3 MB written | 7.25 s, same | **2.43 s**, 0 copied, 5.8 MB |
| churn (1024) | setup | 1.84 s | 1.95 s | 1.62 s |
| churn (1024) | rounds | 4.74 s, 119 KB copied, 4.7 MB written, 205 MB flushed; 14 blocks, 2 live chunks | 4.66 s, same bytes and blocks | **1.72 s**, 0 copied, 3.9 MB, 144 MB; **48 blocks, 42 live chunks** |

**gc-comparison** (one full-scheduling cycle after a seed, 8 churns and clearing the garbage;
retained collector; `/proc/self/io` write bytes):

| Shape (nodes) | base Compacting | Compacting | NonMoving |
|---|---|---|---|
| distinct (16384) | 51.5 s, 16385 copies (1.9 MB), 3.28 GB written; mixed cleaning 29.0 s | 53.3 s, same counts | **22.6 s**, 0 copies, 0.57 GB written; capture prep 0.21 s |
| distinct (4096) | 5.71 s, 147 MB; capture prep 402 ms | 5.61 s, same | 5.32 s, 138 MB; capture prep 51 ms |
| alias (4096) | 79 ms, 385 KB | 80 ms, same | 54 ms, 168 KB |

**Reading.**

- **Compacting is unchanged.** Copies, written, flushed, retired and control bytes are
  identical to base in every cell. Times stay within the run-to-run spread (±4% on the medians
  of the large cells; the few_updates median spread is noise, its minimum equals base).
  The commit path is not touched by this item.
- **NonMoving is never slower than Compacting**, and is much cheaper wherever compaction has
  work. Churn rounds take -63%, root_removal rounds -67%, and the distinct 16384 cycle -56%
  with -83% bytes written, because it skips the mixed cleaner and every survivor copy.
- **Witnessing is cheap.** It replaces a copy with the ranged validation read the copy path
  starts with: capture preparation goes from 402 ms to 51 ms at 4096 survivors. Its cost per
  survivor is the offset witness path's.
- **Where there is no copy work, the modes cost the same.** In the unchanged_heap and
  few_updates rounds, a per-cycle cost independent of survivors dominates (about 566 MB of
  expanded msync for a 4096-node heap). It predates this item and is shared by both modes.
- **Fragmentation is the price.** In churn every replaced node commits in its own
  transaction, and the commit path spreads those records over many chunks (about 6 per
  512 KiB chunk). Compacting gathers the 1024 survivors into 2 chunks (14 blocks). NonMoving
  keeps 42 live chunks (48 blocks, 3.4x), and 684 chunks for 4096 nodes in a one-off run.
  The occupancy stays bounded from round to round: each cycle retires the chunks the previous
  churn emptied. The report's `unreclaimed_mixed_*` counts it, and a `Compacting` cycle
  reclaims it.

Raw ledgers, JSON and binary hashes are kept on Genoa under
`~/.cache/wasmtime-nmz-genoa-20261120/logs/{measure,exp}`.

## Step 8 notes: benchmark MVCC commit path and cost counters (2026-11-19)

**What was wrong.** The benchmark-only MVCC terminal commit (`state.rs`,
`drive_benchmark_mvcc_terminal_commit`) hard-coded undo for its linear memory: it built
`prepare_tmemory_undo_record` images, published them with
`publish_tmemory_undo_before_in_place_write`, and wrote every home before the commit point,
under every logging scheme. Under Redo that logged `TMemoryUndo` entries in a Redo log and wrote
the homes of an uncommitted transaction, the reverse of Redo's sequence (after-images, commit
point, install, retire). It was correct only because recovery still rolls back undo entries in
a Redo build; the Redo benchmark numbers measured undo.

**Fix.** The benchmark path now takes the scheme's steps from the `LoggingScheme` trait, as
`commit_tmemory_owned_inner` and the libcall MVCC path do, with no new feature combinations:

- before the commit point (`write_benchmark_mvcc_before_commit`): log every granule's
  `prepare_tmemory_image` / `publish_tmemory_image`; then, unless the homes follow the commit
  point, write the homes (every image is durable before any home write);
- commit point, unchanged (`publish_commit_lp`, decision `Abortable` -> `ForceCommit`);
- `HOMES_AFTER_COMMIT` on a logged memory (Redo; `homes_after_commit` in the terminal state):
  `force_complete_benchmark_mvcc_commit` installs the homes before the MVCC record is stamped,
  then retires the after-images once (`finish_tmemory_redo_install`, `images_retired`). A
  volatile memory has no log and writes its homes before the commit point under every scheme.

**Retry semantics.** Before the commit point a failure rolls back as before; under Redo
`installed` is empty there, so the rollback restores nothing and the home was never touched.
After the commit point completion is only retried forward: the install loop skips `installed`
granules and retirement runs once, after the last install, so a retry after a fault in the
install neither rewrites a granule's predecessor nor retires images still needed for replay. A
crash at any instant after the commit point recovers by replay. `undo_published` became
`image_logged` (it holds undo or redo images); `installed`, `final_marker` and `lp_published`
were already scheme-neutral. `AfterMemoryInstall` keeps its place per granule before the commit
point (after the image, and the home write when there is one), as in the libcall path; the new
`AfterCommittedMemoryInstall` follows each home install after it. The inside-install test hook
runs where the homes are written, so it stays under the shared file-backed commit read lock.

**Tests** (`benchmark/storage.rs`, run under Zero, Undo and Redo + MVCC):
`mvcc_terminal_commit_orders_homes_by_scheme_and_recovers_at_every_fault_point` copies the
TMemory file and the log at every fault point of one commit (`set_commit_fault_observer_for_test`,
a test-only observer on `MvccRuntime`), checks the home at that instant (untouched until the
commit point under Redo, written before it otherwise) and reopens each copy: old value before
the commit point, new value from it on. `mvcc_terminal_commit_logs_the_scheme_image` checks the
logged roles (`RedoImage` or `TMemoryUndo`) and the commit bit on the last entry.
`mvcc_post_lp_home_install_failure_resumes_forward` fails after the first of two Redo installs,
checks a crash image there replays both values, and retries forward. The three fail before the
fix under Redo + MVCC (undo roles; the home holds the new value before the commit point). The
write-lock test's rollback half now expects no home rollback under Redo.

**Counters in benchmark reports (8b).** Every cell's metrics carry `in_place`: the compiled
scheme's `version_store` (`none`, `pre-image`, `delayed-install`) and the home version store's
counters over the measurement window, through `home_store_counters`: `totals` (running totals'
differences, including `installs_deferred_by_snapshot`, `images_superseded_uninstalled`,
`images_dead_after_out_of_place`, `snapshot_reads_from_store`, `snapshot_home_reads`) and `levels`
(gauges and peaks at the window's end, `HomeStoreCountersSnapshot::LEVELS`). tfunc controls
report `null`. MVCC cells also carry `mvcc_gc`, step 7's `MvccGcSnapshotCounters`
(`gc_snapshot_counters`) over the same window: totals (`full_admissions`, `trace_admissions`,
`trace_admissions_with_snapshots`, `trace_slices`, `steps_deferred`,
`collected_histories_dropped`) and the maxima at its end (`max_snapshot_age`,
`cycle_max_snapshot_age`, `max_versions_kept_for_snapshots`); `null` without MVCC.
`scripts/transaction_cc_bench_report.py` validates both blocks, adds `logging_scheme`,
`in_place_*` and `mvcc_gc_*` CSV columns and "In-place version store" and "MVCC GC beside
snapshots" summary tables (empty columns for older runs). `scripts/transaction-cc-bench.py` already selected the scheme
(`--logging`); it gains `--pmem-log-blocks` (the existing
`WASMTIME_TRANSACTION_BENCH_PMEM_LOG_BLOCKS`), the log capacity Redo's retained images use.

**Limits.** The benchmark workloads touch linear memory only, so the home-store counters stay
zero in every cell until a workload writes objects in place; the report shows the store is
present and idle rather than its cost. The libcall MVCC state's set is `image_logged` too
(renamed from `undo_published` in audit B3).


## Item C: in-place homes with optimistic and timestamp-ordering policies (2026-11-20)

Matrix rule 3 rejected Undo and Redo with `OptimisticValidation` and `TimestampOrdering`
(`components/compatibility.rs`): single-version reads of these policies do not exclude a
committer (`READS_EXCLUDE_COMMITTER`), and under MVCC they were said not to hold write ownership
through publish (`HOLDS_WRITES_THROUGH_PUBLISH`, R10). This section shows what each half needs,
which mechanism provides it and which facts change. Model:
`tests/transaction_gc_tla/inplace_occ` (README there). The rule stays the safety condition; the
facts it reads are made precise.

### What goes wrong without a mechanism

The homes are only written by the commit sequence, never during a transaction's body, so every
hazard lies in the window between a committer's first home write and its CC version bump.

| Window | Undo | Redo |
|---|---|---|
| home write | before the commit point (`install_homes_before_commit`), restored on a pre-commit failure | after it (`finish_after_commit`, or a later install service under a pin) |
| store entry | pending `(c, InHome)` head registered before the write; pre-image `Bytes(before)` below it | pending `Bytes(after)` before the commit point; committed (uninstalled) after it; `InHome` after the install |
| CC version bump | after the commit point (`complete_commit_*`), under the certification permit | same |

A single-version OCC/TO reader records the granule version (`acquire_granule_read`), then copies
the record bytes from the mapped home (`ObjectHeap::with_record_range`). Today nothing orders that
copy with a committer:

1. **Torn read** (both schemes). The copy overlaps an Undo home write or restore, or a Redo
   install. A torn record is a mix of two well-formed records: every slot is still checked by the
   ABI decoder, but slots of one record can be combined with slots of another (a reference next to
   a scalar it was never written with). The doomed transaction computes on it until its commit
   validation fails. This is the opacity hazard.
2. **Dirty read committed** (Undo only). The reader copies the home after an Undo write and before
   the writer fails before its commit point. The writer restores the home and its Store is
   quarantined (`mark_irreversible_install`: recovery owns the homes; the region takes no new
   publication until it runs), so the abort's usual version bump of its write granules never
   happens, while read-only commits of other Stores go on. The reader's validation passes on
   bytes that were never committed: a serializability violation. (A Redo writer, or any writer
   that fails before writing a home, aborts normally and bumps the versions of what it would
   have written, so its readers conflict.)
3. Redo without a store would also let a reader record the old version and read the uninstalled
   image's old home; that already cannot happen (`current_uninstalled_image`), and the version
   bump comes after the commit point, so the reader aborts.

Under MVCC no object read enters the policy: snapshot reads go through the version store under the
domains lock (step 6a/6b), which every registration takes. The R10 question is therefore only
about the writers.

### The mechanism

**Validated current reads (single-version).** A current read of an in-place home asks the
region's home version store for the *newest committed* version, as the GC marker's E read does:

```
loop:
  g = store.generation(id)                          // acquire
  under the shard read lock: chain = chains[id]
     no chain, or the chain's home is another record  -> read the home
     newest committed entry is Bytes(b)               -> answer b (Undo pre-image of a pending
                                                         writer; Redo uninstalled image)
     newest committed entry is InHome                 -> read the home
  read the home: copy the record range out of the mapped home (outside the lock)
  fence(acquire); if store.generation(id) == g -> answer the copy, else retry
```

Writers already bump the shard generation at every chain mutation: Undo registers the pending
head (bump) before the first home write and flips it (bump) only after the restore; a Redo
install bumps before the write and after the flip; the release of a collapsed chain bumps. The
store's `bump_generation` gains a release fence after the bump so that the later plain home stores
cannot be reordered before it (the seqlock writer side; the reader side already had the acquire
fence). A pending head is never answered: the read takes the committed entry below it, so it
never blocks on and never aborts because of an uncommitted writer.

This is a *validated* read, not an exclusion: a copy that overlapped any chain mutation of its
shard is discarded. It is the protocol `read_home_checked` already gives the GC marker, with
the snapshot set to "newest committed".

**Borrowed table records** (R3). The table fast path keeps a borrowed mapped home for the rest of
the transaction, which a later in-place commit could overwrite. Where reads are validated, a
mapped home is never borrowed (`mapped_home_is_current` is false), and the owned read takes the
validated path.

**Why the CC version stays sound.** Let a read record version `v` at `t0` and return the newest
committed content `k` at `t1 > t0`. Commits are stamped in the store before their version bump,
so `k` is at least the commit that produced `v`. If `k` is newer, its committer's bump is still
to come, and it happens while the committer holds the certification permit exclusively on the
object; the reader's own validation takes the permit shared on it, so it runs after that bump and
aborts (a false conflict, never a missed one). If `k` is the version `v` names, the reader's
validation is the usual OCC/TO check. The two orderings that matter are exactly the model's
negative controls: the version must be recorded before the bytes are read (`VersionFirst`), and
the bump must precede the permit release (`BumpBeforeRelease`; it does: the single-version
permit lives to the end of `transaction_commit_single_version_impl`).

**R10 (MVCC, and per-object order in single-version).** The order of a granule's commits is fixed
by the certification permit (`OptimisticCertificationAuthority`), not by the policy's locks: the
permit is exclusive on the write set, taken before the commit registers its in-place entries
(MVCC: before `begin_pending_commit` and the prepare guard; single-version: before
`transaction_commit_single_version_certified`), and released after the stamp (MVCC:
`terminal.certification.take()` after `publish_mvcc_homes`) or the version bump (single-version).
Every MVCC commit takes it whatever the policy, and every single-version commit of a certifying
policy (`CERTIFIES_COMMITS`, all but strict 2PL, which holds its write locks instead). Two
committers of one object therefore register, stamp and publish one after the other, so stamps in
a chain strictly decrease (the store's existing R10 check), for every policy. The design's R10
paragraph already argued exactly this; the matrix rejected OCC/TO only because the fact was stated
per policy as "the policy's locks", which OCC/TO do not have.

### Fact and rule changes

- **CC `HOLDS_WRITES_THROUGH_PUBLISH`** keeps its meaning ("a commit's write set is held exclusively
  until after publish, so per-object commit order equals publish/stamp order") and becomes a
  derived default: `READS_EXCLUDE_COMMITTER || CERTIFIES_COMMITS`. The lock-based policies hold
  their write locks; the certifying policies hold the certification permit (and MVCC commits always
  do). `OptimisticValidation` and `TimestampOrdering` now state `true`; the enum mirror
  (`TransactionConcurrencyPolicy::holds_writes_through_publish`) follows.
- **VersionStore `VALIDATES_CURRENT_READS`** (new): a current read through the store returns the
  newest committed version and never a torn or pending one (`read_current_validated`). True for
  `PreImageStore` and `DelayedInstallStore`, false for `NoVersionStore`; mirrored by
  `VersionStoreKind::validates_current_reads`. New hook `VersionStore::current_read` (default:
  `HomeVersionStore::read_current_validated`), which the object heap calls through
  `SelectedVersionStore`.
- **Derived `VALIDATED_HOME_READS`** (`version_store.rs`): single-version, the policy's reads do not
  exclude a committer, and the store validates current reads. It widens `HOME_OVERLAY` (the
  heap attaches the store) and selects the validated branch of the heap's mapped read and the
  borrow refusal. False for Zero (no store) and for every lock-based build, so those builds compile
  the same code as before.
- **Rule 3** (single-version branch): `READS_EXCLUDE_COMMITTER || VALIDATES_CURRENT_READS` instead of
  `READS_EXCLUDE_COMMITTER` alone: a home read must either exclude a committer or be validated by
  the store. MVCC branch unchanged (`HOLDS_WRITES_THROUGH_PUBLISH`), now true for every policy. The
  rule stays: a policy whose reads do not exclude a committer combined with a scheme whose store
  cannot validate current reads, or a policy that holds no write set through publish, is still
  rejected. With today's components it rejects nothing, so the eight
  {OCC, TO} x {single-version, MVCC} x {Undo, Redo} rows become `ok`.

### Failure and abort behaviour

- A reader never waits for and is never aborted by an uncommitted writer: it reads the pre-image
  (Undo) or the base (Redo) from the store. Retries happen only when a chain mutation of the same
  shard overlaps the copy (bounded by the writers; no livelock in the model, but no fairness is
  claimed: a reader can in principle retry while a shard keeps changing).
- Conflicts are still decided at commit by the policy's validation, as for Zero: a reader whose
  object was committed after it recorded the version aborts.
- **Guarantee given (opacity).** Every value a transaction obtains from an in-place home is a
  complete record of a committed version, never torn and never uncommitted, also in a transaction
  that later aborts. Not given: that a doomed OCC/TO transaction's reads of *different* objects
  are mutually consistent (no incremental validation across objects); the policies give the same
  under Zero logging, and every slot is still checked by the ABI decoder, so an inconsistent
  combination is a wrong value, not a host fault.

### Crash recovery

No change. The commit point, the log images, the order of home writes relative to the commit point
and recovery's repair rules are unchanged; validated reads touch only RAM (the store and a copy).
A reopen starts with an empty store, as before.

### Cost (not optimised)

Only builds that combine an in-place scheme with OCC/TO pay: one shard read lock, a record copy
and two generation loads per mapped home read, and no borrowed table reads. Zero builds and
lock-based in-place builds keep their code (the branch is behind a constant that is false there).
