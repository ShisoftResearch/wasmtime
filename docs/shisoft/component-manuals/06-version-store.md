[Back to overview](00-overview.md)

# 6. Version store: in-place homes under MVCC and GC

Undo and Redo overwrite an object's durable record in place (its *home*).
Three readers need a version the home does not hold: an MVCC snapshot older
than the home's version, the GC marker reading the state at its cut E, and
(Redo) every reader while the newest committed image is not installed yet.
One data structure answers all three: the home version store. This manual
describes the store, the component facade over it, and how GC runs beside
open MVCC snapshots (step 7). Design and history:
`docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`.

## 6.1 The component: `VersionStore`

`transaction/version_store.rs`. The logging scheme selects the store
(`LoggingScheme::VersionStore`); `SelectedVersionStore` is the build's.

| Scheme | Store | `KIND` | `CURRENT_IN_STORE` | `SERVES_SNAPSHOTS` | `SERVES_GC_E_VIEW` | `VALIDATES_CURRENT_READS` | `DRAINED_AT_FULL_REBASE` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Zero | `NoVersionStore` | `None` | no | no | no | no | no |
| Undo | `PreImageStore` | `PreImage` | no | yes | yes | yes | yes |
| Redo | `DelayedInstallStore` | `DelayedInstall` | yes | yes | yes | yes | no |

- `CURRENT_IN_STORE`: the newest committed version may be only in the store,
  so a current read asks the store before the home.
- `SERVES_SNAPSHOTS`: the store answers MVCC snapshot reads, so MVCC may be
  combined with these homes (matrix rule 1).
- `SERVES_GC_E_VIEW` (derived: every kind but `None`): the store reproduces E
  for a marker that runs while transactions commit (rule 4).
- `VALIDATES_CURRENT_READS` (derived: every kind but `None`): a current
  read through the store (`read_current_validated`) returns the newest
  committed version without excluding a committer, never a pending or torn
  one (matrix rule 3, 6.4).
- `DRAINED_AT_FULL_REBASE`: a full MVCC rebase drains the store at once.
  Pre-images drop without a Store; draining delayed installs installs, which
  needs a Store's sink, so the GC call does it after its collection
  (`store/gc.rs`).

**Hooks.** Where versions may go but no Store's durable sink is at hand, each
store says what it does; Zero takes the defaults, which are never reached.

| Hook | Called from | `PreImageStore` | `DelayedInstallStore` |
| --- | --- | --- | --- |
| `advance(store, budget)` | snapshot finish (`MvccRuntime::advance_in_place`), `MvccRuntime::drain_in_place`, the moving epoch's drain (`state/direct_moving_gc.rs`) | drop the pre-images no pin needs (`advance_all`, `drain_pre_images`) | request the install service if an image is held |
| `advance_collected_object` | `forget_collected_object` (GC) | drop the object's unneeded pre-images | – |
| `drain_after_gc_unpin` | `drain_home_versions_after_unpin` (GC E pin ended) | drain; collapsed chains may be released | request the install service; chains stay |
| `snapshot_visible` | `InPlaceStore::select` (MVCC snapshot read) | `visible_entry` | `visible_entry_reading_home` (the home's version too, read under the shard lock) |
| `current_uninstalled_image` | the object heap's current read (`HomeOverlay`), the offset chain read (`state/direct_chain_read.rs`) | – | the newest committed image not yet in its home |
| `current_read` | the object heap's mapped read and the offset chain read under `VALIDATED_HOME_READS` | default: `read_current_validated` (6.4) | default: `read_current_validated` |

**Derived facts** (version store × visibility), each pinned by a const assert
to the feature expression it replaced:

- `SNAPSHOT_PINS_VERSION_STORE = MULTIVERSION && SERVES_SNAPSHOTS`: MVCC
  snapshots read old versions from the store; its retention is pinned by the
  snapshot horizon; certification and the rebase consult it; a mapped record
  may not be borrowed across a later in-place write.
- `VALIDATED_HOME_READS = !MULTIVERSION && !READS_EXCLUDE_COMMITTER &&
  VALIDATES_CURRENT_READS` (store × visibility × CC): single-version reads of
  optimistic validation and timestamp ordering; every mapped home read is the
  store's validated read and no mapped home is borrowed (6.4). False for Zero
  and every lock-based build, whose reads are unchanged.
- `HOME_OVERLAY = CURRENT_IN_STORE || SNAPSHOT_PINS_VERSION_STORE ||
  VALIDATED_HOME_READS`: the object heap reads in-place objects through the
  store first.
- `DEFERRED_INSTALLS = CURRENT_IN_STORE && (!MULTIVERSION || SERVES_SNAPSHOTS)`:
  committed images install after the commit point, possibly later, through the
  install service; their image-log chunks stay until then
  (`DeferredRedoRetirement`), and the owning Store retires them at its next
  transaction end (`poll_redo_retirements`, run at every transaction end, not
  only while a drain request is pending). After a drain, MVCC releases
  collapsed chains in two phases: candidates under the shard read locks, then
  each decided again under the domains lock and its shard's write lock.

## 6.2 The data structure: `HomeVersionStore`

`transaction/home_versions.rs`; one store per region, owned by
`RegionHomeVersions` (`transaction/region_runtime/home_store.rs`), which
`RegionHomeVersions::for_selected_scheme` builds (`None` for Zero).

One chain per overwritten object, newest first, in one of two modes
(`HomeVersionMode`):

- `PreImage` (Undo): the home holds the newest committed image;
  `[(c3, InHome), (c2, Bytes(image after c2)), …]`.
- `DelayedInstall` (Redo): the home holds an older base;
  `[(c3, Bytes(after3)), (c2, Bytes(after2)), (c1, InHome)]`.

Rules fixed by the TLA+ model (`tests/transaction_gc_tla/inplace_version_store`):
the newest committed entry is always retained; Undo registers the entry before
the home is written; the Redo home write and the flip of the head to `InHome`
are one step under the shard write lock; a pending entry counts as +∞ for
retention; the collector reads through `read_bytes` at E, never the home
directly.

**Keys.** `HomeVersionStore<K: HomeKey>` files chains under the
addressing's home key (`HomeAddressing::Key`, the build's is
`SelectedHomeKey`; `SelectedHomeStore` is the region's store): `ObjectId`
under the object table, `DirectHomeKey` (the home
record's data record offset) under offsets. The public methods take the
object identity; an identity key needs nothing more, a location key is
derived at registration (`HomeKey::for_home`) and found again through an
identity index that lists only objects with a chain. A location-keyed chain
cannot follow a home that moves (registration and `relocate_home` refuse it):
offset homes move only in the quiescent moving epoch. For location keys the
seqlock token of an identity-only reader is a store-wide counter bumped with
every shard generation.

**Locking.** One `RwLock` per shard (`HomeKey::shard`, 64 shards); order
`gc_state → MVCC coordinator → MVCC domains → store shard → pin set`. The
snapshot pin is the coordinator's published horizon (an atomic), so a shard
lock never waits for the coordinator mutex. A reader that finds no chain or
`InHome` reads the home outside the lock and validates the shard generation
(seqlock, `read_current_validated`; the test-only `read_home_checked` is the
same loop at a snapshot).

**Pins.** `PinSet` combines the MVCC snapshot pin (`SnapshotPinSource`, the
coordinator's horizon) with the GC E pins (`GcPinRegistry`, `epoch → E`, held
from capture until the replacement authority is durable). An entry is dropped
(Undo) or installed (Redo) only when no pin needs it.

**Writes go through a Store's sink.** The region has no durable writer of its
own (`RegionHomeIo::write_home` fails): the Redo install and the install
service pass the calling Store's sink to the `*_with` methods
(`publish_object_with`, `advance_all_with`, …), and the Undo restore of a
failed commit writes the home through the committing Store
(`TransactionState::restore_object_home`) before it aborts the entry
(`abort_pre_image`, `abort_in_place`).

**Install service (Redo).** Sites without a sink (a snapshot finish, a GC pin
ending, a rebase) only `request_install_service`. Service points install what
the pins allow and retire finished image chunks: the end of a Store
transaction (`clear_active`, when a request is pending), a single-version
Redo commit that registered images (`finish_after_commit`), the MVCC commit's
publish step, every GC call (`store/gc.rs`), in-place compaction, and the
end of a `NonMoving` cycle (`service_installs_after_finalized`).
`InstallPolicy::Lazy` is test-only (`#[cfg(test)]`): production stores
install `AtPublish`.

## 6.3 The commit side

The scheme's commit hooks register entries and resolve them at the commit
point (M02 2.3):

- single-version: `CommitSequence` (`vm/libcalls/single_version_commit/commit_sequence.rs`). Undo
  registers pre-images, writes the homes, stamps and publishes at the commit
  point, restores homes on abort (`PreImageCommit`); Redo registers pending
  after-images, stamps them at the commit point, installs after it
  (`DelayedInstallCommit`).
- MVCC: `MvccCommitSequence` (`vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs`) with the
  scheme-neutral `MvccInPlaceHomes` (`transaction/state/mvcc_in_place.rs`).
  Registration happens in the prepare guard, under the domains lock
  (`MvccPrepareGuard::register_in_place_homes`); an object published *out of
  place* over an existing chain is registered too, so the store head is
  always the newest version (`InPlaceMvcc.tla`, `FixRegisterOop`).

## 6.4 The read side under MVCC

`InPlaceStore::select` (`transaction/mvcc/in_place.rs`) chooses the source of
a snapshot read: the domains chain, the store's bytes, the home, or nothing.
Certification (`latest_committed_timestamp`) takes the newest stamp over the
domains and the store. Under Redo an uninstalled image is visible from its
stamp on; the home's installed base is read under the shard lock.

**Offsets** (design 2026-11-20 §2.9). The RAM domains hold no version of a
persistent offset payload; the home record and the store are the only
sources. A read of a word first checks the home's birth (its commit stamp,
equal to the aux timestamp) against the snapshot, and only a home born at or
before the snapshot asks the store (`Visibility::read_home_version`, under the
domains lock: the store's version at the snapshot, else the home). The order
matters: a chain's first pre-image is stamped with the coordinator baseline
(the domains have no newer stamp), so it would answer a snapshot older than
the object. A home born after the snapshot is read from the RAM history
alone (`Visibility::read_object_history`), which holds only the object's
volatile period before its first promotion. Certification is the same
function; with no domains chain, a collapsed store chain is released as soon
as its stamp is at or below the snapshot horizon
(`release_collapsed_in_place_chains`), after which certification answers the
baseline, the same "no conflict" for every snapshot at or above the horizon.

**Cost.** Undo with a long snapshot keeps full pre-image records for every
overwritten object. Redo with a long snapshot keeps the images it pins out of
their homes, and their redo chunks and image-log blocks in the log, until it
ends and a Store call installs them. Counters (`HomeStoreCounters`, through
`home_store_counters`): `installs_deferred_by_snapshot`,
`installs_blocked_by_snapshot`, `redo_groups_retained` and its peak,
`redo_log_blocks_retained_peak`, `snapshot_reads_from_store`,
`snapshot_home_reads`, `images_superseded_uninstalled`,
`images_dead_after_out_of_place`.

### Validated current reads (single-version, optimistic and timestamp policies)

A policy whose reads do not exclude a committer (`READS_EXCLUDE_COMMITTER`
false) cannot rely on granule locks to keep a home still while it is copied.
Under `VALIDATED_HOME_READS` every mapped read of `ObjectHeap::with_record_range`
calls the store's `current_read` hook, whose default (both stores) is
`HomeVersionStore::read_current_validated`:

1. load the shard generation;
2. under the shard read lock, the newest committed entry of the object's chain
   (if the chain's home is the record being read): `Bytes` is the answer (an
   Undo pre-image while a writer is pending, a Redo image not installed yet);
   `InHome` or no chain means "read the home";
3. copy the requested range out of the mapped home outside the lock, then
   re-check the generation (acquire fence); retry on a change.

Writers bump the generation at every chain mutation, followed by a release
fence (`bump_generation`): Undo registers before its first home write and
flips only after a restore; a Redo install bumps before its write and after
its flip. A pending entry is never an answer, so readers neither wait for nor
abort because of an uncommitted writer; conflicts are found by the policy's
version validation at commit, which runs under the certification permit after
the writer's version bump. `mapped_home_is_current` refuses every borrow of a
mapped home (the table fast path falls back to the owned, validated read).
Guarantee: every value a transaction reads from a home is a complete,
committed version, also in a transaction that later aborts; reads of different
objects in a doomed transaction are not mutually validated (as under Zero).
Cost (not optimised): a shard read lock, a copy and two generation loads per
mapped home read, and no borrowed table reads; `generation_retries` counts
retries. Model: `tests/transaction_gc_tla/inplace_occ`; tests:
`in_place_occ_tests`, `home_versions::tests::*current_read*`.

## 6.5 The GC side: the E view

The marker of an interleaved cycle reads in-place objects at E through the
store (`read_e_through_store`, `EHomeReader` in `transaction/retained_view.rs`),
holding a GC E pin from capture to the handoff (`pin_gc_e_view`,
`release_gc_e_pin`). Model: `tests/transaction_gc_tla/inplace_gc_view`.
Counters: `gc_e_overlay_hits`, `gc_e_home_reads`, `gc_pin_duration_ns`.

## 6.6 GC beside open MVCC snapshots (step 7)

`transaction/gc_step.rs`. A GC call is admitted in one of two ways
(`MvccVisibility::begin_gc_admission`, `TransactionState::gc_call_traced`):

- **full barrier**: no snapshot open, no commit pending; for the call, new
  snapshots and commit registrations are refused ("persistent GC is active",
  `MvccCoordinator`); the history is rebased; every step may run;
- **trace admission**: snapshots may begin and end, a commit registered before
  the call may publish, new commit registrations are refused; each step asks
  for what it needs (`gc_step_admits`). The trace steps (marking slices,
  closing, F seal and handoff) read only the retained E view and reclaim
  nothing, so they ask nothing and have no `GcStep`:

| Step (`GcStep`) | Runs while (`GcVisibilityNeed`) | Why |
| --- | --- | --- |
| `Capture`: the E cut, or a cycle recovered from its manifest | no commit pending | a durable but unstamped commit would be in E's inventory but not at E |
| `Reclaim`: forgetting, whole-dead retirement, copying, control retirement | no snapshot older than E | an older snapshot can reach what is garbage at E; under Redo images are installed first (`prepare_gc_reclaim`); on offsets a control slice also waits until no image is uninstalled (install before the seal, M03 3.4.7) |
| `Quiescent`: in-place compaction that moves a home, the offset moving epoch over in-place homes, maintenance replay | full barrier | compaction and the epoch need the store drained, which needs the rebase; the epoch is skipped for the cycle instead of deferring the call (M03 3.4.7) |

`RECLAIM_NEEDS_QUIESCENCE = MULTIVERSION && IMMUTABLE_VERSION_RECORDS`
(`components::derived`: `Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS && !LoggingScheme::IN_PLACE_OBJECTS`):
under Zero offset addressing a snapshot reads superseded durable records, so
reclamation waits for no snapshot at all. Under Undo and Redo on offsets the
history is in this store, so reclamation runs beside snapshots at or after E
(test `in_place_offset_tests::mvcc::reclamation_runs_beside_a_snapshot_at_or_after_e`).
Under Redo the control seal additionally needs every committed image
installed, since recovery replays no log entry before the seal's cut: a
snapshot older than a commit made during the cycle keeps the slice blocked
until it ends (`in_place_offset_tests::mvcc::redo`). Collected objects take their MVCC
history with them (`Visibility::forget_collected_object`). No full rebase
runs while a GC E pin is held. A step that may not run defers the call, with
the cycle intact.

`Visibility` carries the GC hooks with single-version defaults
(`gc_cut_timestamp`, `gc_need_met`, `forget_collected_object`,
`note_gc_trace_slices`); single-version calls always hold the full barrier.

**Model.** `tests/transaction_gc_tla/mvcc_snapshot_gc` (`MvccSnapshotGc.tla`),
for Zero, Undo and Redo: safety configurations `safe_*`, liveness `live_*`,
and one control per rule (`bad_capture_pending_*`, `bad_reclaim_ignores_snapshots*`,
`bad_no_read_validation*`, `bad_keep_collected_history`,
`bad_reclaim_uninstalled_redo`, `bad_rebase_with_snapshots`;
`bad_old_barrier_live` shows the starvation of the old barrier).

**Counters** (`MvccGcSnapshotCounters`, through `gc_snapshot_counters`):
`full_admissions`, `trace_admissions`, `trace_admissions_with_snapshots`,
`trace_slices`, `steps_deferred`, `collected_histories_dropped`,
`max_snapshot_age`, `cycle_max_snapshot_age`, `max_versions_kept_for_snapshots`.

## 6.7 Benchmark reports (step 8)

Every benchmark cell's metrics carry `in_place`: the compiled
`version_store` (`none`, `pre-image`, `delayed-install`) and the store's
counters over the measurement window (`totals`, and `levels` from
`HomeStoreCountersSnapshot::LEVELS`). MVCC cells also carry `mvcc_gc`
(6.6 counters). `scripts/transaction_cc_bench_report.py` turns them into CSV
columns and summary tables; `scripts/transaction-cc-bench.py` selects the
scheme (`--logging`) and the PMEM log capacity (`--pmem-log-blocks`).
Limit: the benchmark workloads touch linear memory only, so the store counters
stay zero until a workload writes objects in place.

In-place homes on offsets add (design 2026-11-20, phase 5; all also CSV
columns): `homes_written_in_place` (commit-time home overwrites, either
addressing; delayed Redo installs stay `installs`),
`moving_epochs_skipped_{snapshot,gc_pin,uninstalled_image,store_versions,image_body}`
and `moving_bootstraps_deferred` (M03 3.4.7). They are incremented through
`TransactionRegionRuntime::count_in_place`, which compiles out for Zero, off
the commit and read paths except the one increment per in-place home write.

Rule B's `aborted_births_forgotten` and `orphan_births_dropped` (M02 2.3.6)
are not the store's: the direct-chain registry keeps them
(`direct_chain::DirectChainCounters`, read by the `#[cfg(test)]`
`DirectChain::counters`, which the benchmark report calls) in
every scheme on offsets, Zero included, and the report puts their window
differences into the same `in_place.totals` under the same names (and CSV
columns `in_place_aborted_births_forgotten`, `in_place_orphan_births_dropped`).
So a Zero offset cell has `version_store` `none` and totals holding only
these two; an object-table cell (no rule B) has neither, with or without a
store. Before 2026-11-23 they were `HomeStoreCounters` fields: Undo/Redo
reported them (as 0 on the object table) and Zero offset did not.

## 6.8 Models

| Model | Checks |
| --- | --- |
| `tests/transaction_gc_tla/inplace_version_store` (`InPlaceVersions.tla`, `InPlaceMvcc.tla`, `InPlaceMvccRedo.tla`, `InPlaceMvccGuard.tla`) | retention, register/abort/install, MVCC registration of out-of-place publications, Redo + MVCC, no rebase under an E pin |
| `tests/transaction_gc_tla/inplace_gc_view` (`InPlaceGcView.tla`) | the marker's E view, pins, resumed closing |
| `tests/transaction_gc_tla/mvcc_snapshot_gc` (`MvccSnapshotGc.tla`) | step 7 |
| `tests/transaction_gc_tla/inplace_occ` (`InPlaceOcc.tla`) | validated current reads and the commit latch under optimistic and timestamp policies, single-version and MVCC (item C) |
| `tests/transaction_gc_tla/inplace_offset_homes` (`InPlaceOffsetHomes.tla`) | the store keyed by the home word on offsets, D1, GC with frame witnesses, the moving epoch's admission (design 2026-11-20) |
| `tests/transaction_gc_tla/inplace_offset_move` (`InPlaceOffsetMove.tla`) | the moving epoch in three durable steps with crashes, leftover image bodies, the seal's cut (phase 4) |
| `tests/transaction_gc_tla/aborted_births` (`AbortedBirths.tla`) | rule B on offsets (phase 3c) |

Each directory has a `README.md` mapping model actions to code and a
`check.py` that runs every configuration against its expected result.

## 6.9 Adding a variant: version store

Every place a new version store kind must be named. A store is not chosen
by a feature of its own: the logging scheme names it
(`LoggingScheme::VersionStore`), so a new kind arrives with a new scheme
(M02 2.7) or replaces an existing scheme's store. Paths are relative to
`crates/wasmtime/src/runtime/transaction/`. Steps marked *optional* are
needed only for the reason given. The contract of each item is in the
`///` docs of `VersionStore` and `HomeIo`.

1. **Store type.** `version_store.rs`: a unit type and `impl VersionStore`:
   `KIND`, `CURRENT_IN_STORE`, `SERVES_SNAPSHOTS`, `DRAINED_AT_FULL_REBASE`;
   override the derived `SERVES_GC_E_VIEW` and `VALIDATES_CURRENT_READS`
   only if the kind does not keep their guarantee; override the hooks
   (`advance`, `advance_collected_object`, `drain_after_gc_unpin`,
   `current_uninstalled_image`, `current_read`, `snapshot_visible`) where
   the kind differs from the defaults (6.1 table). No hook may need a
   Store's durable sink.
2. **Kind and mirrors.** `version_store.rs`: a `VersionStoreKind` variant
   and its arms in `serves_snapshots`,
   `validates_current_reads` and `serves_gc_e_view` (read by the
   compatibility matrix for builds not compiled in).
3. **Data structure mode.** `home_versions.rs`: a `HomeVersionMode` variant,
   its arm in `HomeVersionMode::for_kind`, and the mode's branches of
   `HomeVersionStore` (registration, abort, advance; the `match
   self.config.mode` sites). A kind that keeps no chains maps to `None` and
   the region keeps no store (`RegionHomeVersions::for_selected_scheme`,
   `region_runtime/home_store.rs`). *Optional:* an `InstallPolicy` if
   versions install into homes after the commit.
4. **Scheme binding.** The scheme's `type VersionStore` (`logging/mod.rs`),
   and the const assert at the end of `version_store.rs` that maps each
   scheme to its kind.
5. **Const-assert pins.** The pins of the store facts and of
   `SNAPSHOT_PINS_VERSION_STORE`, `VALIDATED_HOME_READS`, `HOME_OVERLAY` and
   `DEFERRED_INSTALLS` (`version_store.rs`) are written over the logging
   features: extend each one the new kind changes.
6. **No `Selected*` edit, no Cargo feature, no build-script check.**
   `SelectedVersionStore` is derived from `SelectedLoggingScheme`, and the
   feature and its checks are the scheme's.
7. **Compatibility matrix.** Rules 1, 3 and 4 read `SERVES_SNAPSHOTS`,
   `VALIDATES_CURRENT_READS` and `SERVES_GC_E_VIEW` through the scheme's
   `version_store()` (`components/compatibility.rs`): no edit unless the
   kind needs a new rule. The golden table (`components/compatibility_golden.txt`)
   changes only through the scheme's rows. `TransactionBuildComponents`
   names no store.
8. **Visibility hooks.** Under MVCC the visibility reads the store
   (`Visibility::home_version_snapshot_pin`, `attach_home_version_store`,
   `release_collapsed_home_chains`, `read_home_version`; MVCC:
   `mvcc/in_place.rs` and `mvcc/visibility.rs`): check that a snapshot read
   and certification see the new kind's versions.
9. **Benchmark names.** `benchmark/runner.rs` (`in_place_metrics_between`
   names each `VersionStoreKind`).
10. **Tests.** Unit tests of the data structure in `home_versions.rs`
    (`mod tests`, both modes, both `HomeKey`s); the scheme's in-place test
    modules (M02 2.7, step 11); and, if the kind changes the protocol, the
    TLA+ model `tests/transaction_gc_tla/inplace_version_store` (6.8).
11. **Scripts.** No script enumerates version stores; they follow the
    scheme's `LOGGING_SCHEMES` entry in `scripts/transaction-cc-bench.py`.
12. **Manual.** 6.1 and 6.4 to 6.6 of this manual, M02 2.6, M00 0.1 and 0.3.
