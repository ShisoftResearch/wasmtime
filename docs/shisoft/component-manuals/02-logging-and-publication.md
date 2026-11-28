> Part of the [component interface manual](00-overview.md). Describes commit `9da5ed8d16`; the fallback rule (2.2), the guard table (2.5.4), the scheme comparison (2.6) and known limits (2.9) describe `6d34ebf0b3`; the trait listing (2.2) and 2.7 describe `refactor/review-pass-2026-11-22`; the commit order (2.3), the recovery paths (2.4) and 2.7 were rechecked against `5460f25b17` (2026-11-25), and names, counts and file references throughout.

# 2. Durability logging schemes and transaction publication

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/`, `docs/` or `tests/`. Everything below was read from the code. Where
a design note disagrees, the code is described and the difference is listed
under 2.10.

## 2.1 Overview

A build compiles in one *primary* logging scheme. Object storage defines it;
transactional linear memory (tmemory) follows it.

- **Zero** (default). Objects are written out of place as new versions, so the
  data records are the log. Tmemory uses undo, in place.
- **Undo**. Objects live in mutable in-place *homes*. Before-images are logged,
  then homes are overwritten before the commit point. Tmemory uses undo.
- **Redo**. Objects live in in-place homes. After-images are logged, the
  transaction commits, then homes are installed. Tmemory uses redo.

All three schemes use the same commit point: bit 0 of `tx_meta` on the last
log entry of the transaction's run. They differ in what is durable before that
point, what happens after it, and what recovery does. A transaction never
mixes mechanisms, so no cross-scheme decision record exists.

Durable writes go through a *stream*: a numbered log segment leased from the
region runtime. A Store keeps its lease across transactions when the outcome
is clean (2.5).

## 2.2 Scheme selection: the `LoggingScheme` trait

### Purpose

Each scheme is a type implementing `LoggingScheme`. The build selects exactly
one through the `SelectedLoggingScheme` alias, the same pattern as the
concurrency-control policies (`ConcurrencyControl` +
`SelectedConcurrencyControl`), so every call is statically dispatched and there
is no `dyn`. The trait's constants describe the scheme; its hooks are the
scheme-specific steps of the commit sequence (2.3). The public
`TransactionLoggingScheme` enum still names a scheme for manifests, build
reports and errors; its methods delegate to the scheme types.

### Files and key types

| Item | Location |
|---|---|
| `trait LoggingScheme` | `transaction/logging/mod.rs` |
| `ZeroLogging`, `UndoLogging`, `RedoLogging` | `transaction/logging/mod.rs` |
| `type SelectedLoggingScheme` (one per feature) | `transaction/logging/mod.rs` |
| `trait CommitSequence: LoggingScheme` (the scheme's steps of the single-version commit; single-version builds) | `vm/libcalls/single_version_commit/commit_sequence.rs`; impls `commit_sequence/{undo,redo}.rs` |
| `CommitRollback<S>` (the commit's RAM rollback journal, holding `S::HomeCommit`) | `vm/libcalls/single_version_commit.rs` |
| `trait MvccCommitSequence: LoggingScheme` (the scheme's steps of the MVCC terminal commit; MVCC builds) | `vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs`; impls `mvcc_commit_sequence/{undo,redo}.rs` |
| The commit drivers (`CommitDriver` for `SelectedVisibility`, M01 1.5) | `vm/libcalls/single_version_commit.rs`, `vm/libcalls/mvcc_commit.rs` |
| Version store facts (`type VersionStore`) | `transaction/version_store.rs` |
| Cross-component rules | `transaction/components/compatibility.rs` |
| `enum TransactionLoggingScheme { Zero, Undo, Redo }` (public identity) | `transaction/logging/mod.rs` |
| Mutual exclusion of the logging features | `crates/wasmtime/build.rs` (`check_transaction_component_selection`) |
| Cargo features | `crates/wasmtime/Cargo.toml` |
| Re-exports | `transaction/mod.rs` (`TransactionLoggingScheme` public; `LoggingScheme`, `SelectedLoggingScheme` crate-private) |
| `TransactionBuildComponents::logging` | `transaction/components.rs`, filled from `SelectedLoggingScheme::KIND` |
| Manifest encode / check | `transaction/reopen.rs` |
| Unit tests | `transaction/logging/tests.rs` (manifest codes), `transaction/components/compatibility/tests.rs` (rules) |

### Cargo features

```toml
transaction-logging-undo = ["transaction", "transaction-gc-reference"]
transaction-logging-redo = ["transaction", "transaction-gc-reference"]
```

Neither feature selects Zero. Both together fail to compile. Both features
enable the reference collector, the default collector of in-place homes
(`compatibility::default_collector`). The concurrent collectors are admitted
too and are selected explicitly.

### The trait

```rust
pub(crate) trait LoggingScheme: 'static {
    const KIND: TransactionLoggingScheme;      // public identity
    #[cfg(test)]
    const NAME: &'static str;                  // "zero" | "undo" | "redo"
    const MANIFEST_BITS: u8;                   // Zero 0, Undo 0x10, Redo 0x20
    const IN_PLACE_OBJECTS: bool;              // Undo, Redo
    const HOMES_AFTER_COMMIT: bool;            // Redo
    const ACCEPTS_REDO_RECORDS: bool;          // Redo
    const IMAGE_RETIREMENT_NEEDS_FLOORS: bool = !Self::HOMES_AFTER_COMMIT;
    const CERTIFIED_COPY_ALLOWED: bool = !Self::IN_PLACE_OBJECTS;
    const GC_CONTROL_CAPTURE: bool = Self::CERTIFIED_COPY_ALLOWED; // rule 5
    type VersionStore: VersionStore;           // NoVersionStore | PreImageStore | DelayedInstallStore
    const VERSION_STORE: VersionStoreKind = <Self::VersionStore as VersionStore>::KIND;

    // prepare (before the commit point)
    fn stage_object_payloads(state: &mut TransactionState, object_table: &mut ObjectTable,
                             publications: &mut Vec<PendingPublication>,
                             home_updates: &mut Vec<ObjectHomeUpdate>) -> Result<()>;
    fn publish_object_image(state: &mut TransactionState, stream_id: u32, txid: u32,
                            update: &ObjectHomeUpdate, version: u32) -> Result<PendingCommitLogEntry>;
    type TMemoryImage;                         // PendingGranuleUndo (Zero, Undo) | PendingGranuleRedo (Redo)
    const IMAGE_LOG: DurableDataStream;        // TMemoryUndo (Zero, Undo) | RedoImage (Redo)
    fn prepare_tmemory_image(tmemory: &TMemory, owner_instance: Option<u32>, memory_index: u32,
                             granule_index: u64, bytes: &[u8]) -> Result<Self::TMemoryImage>;
    fn publish_tmemory_image(state: &mut TransactionState, stream_id: u32, txid: u32,
                             image: &Self::TMemoryImage) -> Result<PendingCommitLogEntry>;
}

// transaction/logging/mvcc.rs (MVCC builds; the module is gated once, on its
// `mod` line): the image hook only an MVCC terminal commit needs.
trait MvccLoggingScheme: LoggingScheme {
    fn prepare_tmemory_image_within_capacity(/* as prepare_tmemory_image */)
        -> Result<Self::TMemoryImage>;          // a granule beyond the old size, within the
                                                // capacity the commit reserved
}

// vm/libcalls/single_version_commit/commit_sequence.rs (single-version builds):
// steps that need the VM store and the commit's rollback journal. Zero takes
// every default.
trait CommitSequence: LoggingScheme + Sized {
    type HomeCommit: Default;   // () | PreImageCommit (Undo) | DelayedInstallCommit (Redo)
    fn install_homes_before_commit(store: &mut dyn VMStore, stream_id: u32, txid: u32,
        home_updates: &[ObjectHomeUpdate], rollback: &mut CommitRollback<Self>) -> Result<()>;
                                // Undo: register pre-images, write homes; Redo: register after-images
    fn at_commit_point(homes: &mut Self::HomeCommit) -> Result<()>;    // stamp the version store
    fn finish_after_commit(store: &mut dyn VMStore, stream_id: u32, txid: u32,
        redo_installs: RedoTMemoryInstalls, home_updates: &[ObjectHomeUpdate],
        homes: &mut Self::HomeCommit) -> Result<()>;                   // Redo: install homes and memory
    fn abort_homes(store: &mut dyn VMStore, homes: &mut Self::HomeCommit); // the commit point was not attempted
}

// vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs (MVCC builds). The in-place state,
// MvccInPlaceHomes, is shared; registration, image logging, relocation,
// version notes and rollback act on it the same way for every scheme.
trait MvccCommitSequence: LoggingScheme {
    fn write_homes_before_commit(store: &mut dyn VMStore, visibility: &Arc<MvccRuntime>,
        stream_id: u32, txid: u32, homes: &mut MvccInPlaceHomes) -> Result<()>; // Undo
    fn publish_homes(store: &mut dyn VMStore, stream_id: u32, durable: bool,
        homes: Option<&mut MvccInPlaceHomes>) -> Result<()>;
                                // after the record is stamped. Undo: drop pre-images;
                                // Redo: install, retire image chunks
}
```

Contracts:

- The constants state a scheme's properties, and these production decisions
  read them through `SelectedLoggingScheme`: home updates in the commit
  driver, the paged-GC control-capture gate and the mixed cleaner's start
  phase (`CERTIFIED_COPY_ALLOWED`), image-log retirement floors
  (`IMAGE_RETIREMENT_NEEDS_FLOORS`), the Redo record-format switch
  (`ACCEPTS_REDO_RECORDS`, as `REDO_FORMAT` in `vm/memory/tmemory/durable_log.rs`),
  the manifest bits, the build report (`KIND`) and the benchmark label (`NAME`, `#[cfg(test)]`:
  the benchmark is a test module).
  No shared code branches on the logging features. The 35 non-test gates
  (2026-11-25, M00 0.2) are the selection (3, `logging/mod.rs`), the
  const-assert pins (13 in `version_store.rs`, 2 in `components/derived.rs`,
  2 in `gc_step.rs`) and declarations of test modules and test helpers
  (11 in `transaction/mod.rs`, 3 in `vm/libcalls.rs`, 1 in
  `region_runtime.rs`). Scheme-specific steps
  are hooks (`CommitSequence`, `MvccCommitSequence`, `VersionStore`); shared
  code otherwise reads the constants above and the version-store facts.
- `stage_object_payloads` produces new-version publications (Zero) or home
  updates (Undo, Redo). For in-place schemes it calls
  `commit_object_payloads_into_with_homes`, which still falls back to
  publications on logs without in-place homes (see below).
- `publish_object_image` and `publish_tmemory_image` log an image before the
  commit point and return its marker; the last marker carries the commit bit.
  Zero has no in-place object homes, so its `publish_object_image` is never
  reached; it shares the undo path its linear memory uses.
- `install_homes_before_commit` runs after every image is durable and before
  the commit point. Undo registers each pre-image in the version store first,
  marks the install irreversible in `CommitRollback`, then writes the homes;
  Redo registers its after-images (pending, invisible).
- `at_commit_point` runs right after the commit-point publication and
  stamps the commit in the version store (Undo also drops the pre-images no
  pin needs). There is no hook before the publication: whether the commit
  point was attempted is read from the publication's phase, which changes
  only when the durable commit operation is entered
  (`publish_commit_lp_authority`, 2.3.2). From then on recovery, not this
  process, decides the homes.
- `finish_after_commit` runs only after a durable commit point. Redo installs
  the object homes through the version store (as the pins allow) and the
  linear memory, then retires or parks the image chunks; the others have
  nothing left. A failure quarantines the publication for recovery.
- `abort_homes` runs when the commit fails before its commit point was
  attempted: Undo restores each written home and flips its entry; Redo drops
  its pending entries.
- `MvccCommitSequence`: see 2.3.6.

### Enum methods

The public enum keeps its methods for code that must name a scheme other than
the compiled one (reading a manifest, tests):

```rust
pub const fn compiled() -> Self                              // SelectedLoggingScheme::KIND
pub(crate) const fn in_place_objects(self) -> bool           // the variant's IN_PLACE_OBJECTS
pub(crate) const fn gc_control_capture(self) -> bool         // the variant's GC_CONTROL_CAPTURE (rule 5)
#[cfg(test)]
pub(crate) const fn homes_after_commit(self) -> bool         // the variant's HOMES_AFTER_COMMIT
#[cfg(test)]
pub(crate) const fn manifest_bits(self) -> u8                // the variant's MANIFEST_BITS
pub(crate) const MANIFEST_MASK: u8 = 0b0011_0000;
pub(crate) fn from_manifest_bits(byte: u8) -> Result<Self>   // fails on code 3 (0x30)
pub(crate) const fn version_store(self) -> VersionStoreKind  // the variant's VERSION_STORE
```

`MANIFEST_BITS` are bits 4-5 of the checked manifest's recovery-format byte;
the collector format owns bits 0-3. Zero is 0, so older manifests read as Zero
and new Zero manifests are byte-identical.

### Manifest binding

`CheckedModule::manifest_format()` writes `collector.recovery_format() |
SelectedLoggingScheme::MANIFEST_BITS` (`transaction/reopen.rs`). On reopen the
stored scheme must equal `SelectedLoggingScheme::KIND`, or setup fails with
"persistent logging scheme mismatch". The collector format is
then compared with the scheme bits masked out.

Redo formats also fail closed at the record level. `REDO_FORMAT` is
`SelectedLoggingScheme::ACCEPTS_REDO_RECORDS`, true only in Redo builds
(`vm/memory/tmemory/durable_log.rs`). Other builds reject
block kind 5, log role 3 and data role 4.

### Restrictions (the compatibility matrix)

The rules that combine the logging scheme with another component live in
`transaction/components/compatibility.rs`, not in the scheme. Zero accepts
every combination. For in-place homes (Undo, Redo) the matrix reads each
component's own facts:

| Rule | Rejected | Facts read |
|---|---|---|
| MVCC needs a version store that serves snapshots: **Undo (6a) and Redo (6b) accepted** | none of the compiled schemes (Zero needs no store) | visibility `MULTIVERSION`; version store `SERVES_SNAPSHOTS` |
| Mutable homes (rule 2): **object table and offsets accepted** (offsets: one home record per object; the phased rule 7 is retired) | none of the compiled addressings | addressing `MUTABLE_HOMES` |
| A home read excludes a committer or is validated by the store (single-version); the commit holds its write set through publish (MVCC, R10): **every policy accepted** (item C) | none today | CC `READS_EXCLUDE_COMMITTER`, `HOLDS_WRITES_THROUGH_PUBLISH`; version store `VALIDATES_CURRENT_READS` |
| Interleaved marking needs a store that reproduces E (per GC call) | none today | version store `SERVES_GC_E_VIEW` |
| `NonMoving` reclamation needs every survivor-moving step to be skippable (per GC call, rule 5) | none today (Zero's control capture witnesses survivors in place in a `NonMoving` cycle, under both addressings) | logging `GC_CONTROL_CAPTURE`; addressing `GC_WITNESSES_SURVIVORS`, `GC_MOVING_EPOCH`; collector `OFFSET_RELOCATION` |

Every collector is accepted with every scheme: the concurrent markers read E
through the version store. Reference is only the default
(`compatibility::default_collector`). Every policy is accepted
(`transaction/components/compatibility/tests.rs`); under
`OptimisticValidation` and `TimestampOrdering` single-version reads of a home
are the version store's validated reads (M06 6.4). The recorded
accept/reject table, with exact error text, is
`transaction/components/compatibility_golden.txt`.

Call sites: `TransactionComponentConfig::validate` (`transaction/components.rs`,
for the requested build), `CheckedModule::with_storage_backend`
(`transaction/reopen.rs`, for the compiled build) and, per GC call,
`compatibility::validate_gc`. Error messages name the scheme with `{:?}`.

### Fallback for logs without in-place homes

`TxDurableLog::supports_in_place_object_homes()` (`transaction/persist.rs`)
is true only for a non-volatile backend whose `TxDurableLogBackend` says so.
`DurableRegionLog<R>` (single-region native log, file-backed or DAX) returns
true (`transaction/persist.rs`). The trait default is false
(`TxDurableLogBackend::supports_in_place_object_homes`). When it is false, `commit_object_payloads_into_with_homes`
(`transaction/state.rs`) produces no home updates, and objects are
published as new versions, as in Zero. Tmemory still uses the compiled scheme.
This is a silent fallback, not a setup error, except under offsets
(`derived::HOMES_NEED_IN_PLACE_LOG`): there a durable log without in-place
homes fails the commit, since an out-of-place version would become a chain
successor; volatile logs still fall back.

## 2.3 The commit sequence: prepare, commit point, finish

### Where it is defined

The scheme-specific steps are the hooks of `LoggingScheme`, `CommitSequence`
and `MvccCommitSequence` (2.2). The drivers call them through
`SelectedLoggingScheme`; they contain no scheme branches.

- `transaction_commit_single_version_certified`
  (`vm/libcalls/single_version_commit.rs`): the single-version commit.
  Order: tmemory images (`commit_staged_tmemory_records`, using
  `prepare_tmemory_image` / `publish_tmemory_image`); `stage_object_payloads`;
  new-version publications; `HomeAddressing::finalize_home_updates`; one
  `publish_object_image` per home update;
  `install_homes_before_commit`; **the shared commit
  point** (`publish_transaction_commit_authority`); `at_commit_point`;
  `finish_after_commit`. On an error, `CommitRollback::finish_on_error` calls
  `abort_homes` unless the commit point was attempted, and then restores the
  RAM state.
- `commit_tmemory_owned_inner` (`transaction/state.rs`, `#[cfg(test)]`: used
  by tests and the benchmark kernels): a linear-memory-only commit. It uses the tmemory hooks
  and orders the home writes by `HOMES_AFTER_COMMIT`.
- The MVCC terminal commit (`vm/libcalls/mvcc_commit.rs`) runs under every scheme and
  calls the in-place steps of `vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs` in every
  MVCC build; they are no-ops unless the commit registered an object in the
  home version store, which happens only where `SNAPSHOT_PINS_VERSION_STORE`
  holds (Undo + MVCC since 6a, Redo + MVCC since 6b). The two steps whose
  effect differs by scheme are the hooks of `MvccCommitSequence`
  (`write_homes_before_commit`: Undo writes the homes before the commit
  point; `publish_homes`: Undo drops pre-images, Redo installs through the
  store and retires its image chunks), implemented in
  `mvcc_commit_sequence/{undo,redo}.rs`. Linear memory reads
  `HOMES_AFTER_COMMIT` and logs its images through
  `LoggingScheme::prepare_tmemory_image` (audit B3).

What stays shared, outside the trait: the commit point itself (the commit bit
on the transaction's last log entry), offset `direct_commit` validation,
`MemorySize` records, quarantine-on-error, stream leases and recovery, which
acts on the record roles it finds in the log.

| Scheme | Prepare (before the commit point) | Commit point | Finish (after it) |
|---|---|---|---|
| Zero | data records durable, then one log entry each | commit bit on the last entry | object-table install; undo-chunk cleanup |
| Undo | before-images durable, then homes written in place and made durable | commit bit on the last image entry | retire undo chunks |
| Redo | after-images durable | commit bit on the last image entry | install homes and make them durable, then retire redo chunks |

### 2.3.1 Publication owner: `ActivePublication`

`ActivePublication` (`transaction/state.rs`) is the one publication route
of a transaction. It holds the transaction id, an optional stream lease, a
`BoundPublication` binding, a phase, and two flags:

- `image_logged`: an undo or redo image was logged;
- `records_published`: object, root or size records were published.

`PublicationPhase` (`transaction/state.rs`):

| Phase | Entered by | Meaning |
|---|---|---|
| `Prepared` | `prepare_active_publication` | Bound; no durable effect yet. |
| `EffectsStarted` | `mark_uncommitted` on the first image or record write | Durable uncommitted state may exist. |
| `CommitAttempted` | `publish_commit_lp_authority`, just before the LP | Outcome unknown until the LP returns. |
| `CommitAcknowledged` | `mark_commit_lp` after a durable LP | Committed. |
| `RecoveryRequired` | LP error, or `quarantine_active_publication_for_recovery` | Store must be discarded and recovered. |

`CommitAttempted` and `RecoveryRequired` are sticky. In those phases every
further publication call fails, `release` fails, and `Drop` marks the binding
recovery-required (`transaction/state.rs`). The unwind checkpoint
treats `CommitAttempted`, `CommitAcknowledged` and `RecoveryRequired` as
protected (`transaction/state/unwind.rs`).

### 2.3.2 Steps and their contracts

All publish methods require that `(stream_id, txid)` equal the prepared
binding, that the binding belongs to the current thread's active transaction,
and that the phase is not `CommitAttempted` or `RecoveryRequired`
(`publication_binding`, `transaction/state.rs`).

```rust
// transaction/state.rs
pub(crate) fn prepare_active_publication(&mut self) -> Result<()>
pub(crate) fn durable_publication_ids(&mut self) -> Result<(u32, u32)>
```
Prepare once per transaction, before any durable write. It takes the held
lease or a fresh one, binds it (2.5.3), and stores `ActivePublication` in
`Prepared`. Repeated calls are no-ops. Without a shared region runtime it
prepares a volatile publication with no lease.

```rust
// transaction/state.rs
pub(crate) fn publish_tmemory_undo_before_in_place_write(
    &mut self, stream_id: u32, txid: u32, undo: &PendingGranuleUndo,
) -> Result<PendingCommitLogEntry>
```
Log one before-image. Marks the publication uncommitted and `image_logged`,
adds the stream to `uncommitted_publication_streams`, and records the image's
chunk in `pending_linear_undo_chunks`. Durable order
(`transaction/persist.rs`): data record in the `TMemoryUndo` data stream
(a `LinearUndo` chunk), `flush_data`, `fence`, log entry with role
`TMemoryUndo`, `flush_log`, `fence`. Contract: on return the image is durable,
so the caller may overwrite the home.

```rust
// transaction/state.rs
pub(crate) fn publish_tmemory_redo_before_commit(
    &mut self, stream_id: u32, txid: u32, redo: &persist::PendingGranuleRedo,
) -> Result<PendingCommitLogEntry>
```
Log one after-image. Same flags, but the chunk goes to `pending_redo_chunks`,
which stay needed past the commit point. Durable order
(`transaction/persist.rs`): data record in the `RedoImage` data stream
(tag `0xC000_0000`, a `RedoLog` chunk), `flush_data`, `fence`, log entry with
role `RedoImage`, `flush_log`, `fence`. The home is not touched.

```rust
// transaction/state.rs
pub(crate) fn publish_object_image_before_commit(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<PendingCommitLogEntry>
// transaction/state.rs
pub(crate) fn write_object_home(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<()>
```
Object images reuse the two tmemory paths with the object's packed id and
domain (`TStruct`/`TArray`). The image version comes from
`TransactionRegionRuntime::next_object_image_version()`
(`transaction/region_runtime.rs`), a clock seeded above every image
version in the log: recording the recovered floor raises the clock to it,
so issuing a version is one atomic step and takes no lock. Under Redo the after-bytes are logged, otherwise the
before-bytes. `write_object_home` calls `overwrite_object_home_in_region`
(`transaction/persist.rs`). It checks that the target header has the
same logical id, home version, role `TObjectPub` and length; that the block is
a live `ObjectData` chunk; and that the object header bytes are unchanged.
Then it writes only the record, flushes it and fences. `ObjectHomeUpdate`
(`transaction/object_table.rs`) is built by `object_home_update`
(`object_table.rs`). It re-encodes the new values with the home's own version, so the
header, length and original log entry stay valid, and it requires the record
size to stay the same.

```rust
// transaction/state.rs
pub(crate) fn publish_object_publications_before_commit_with_markers(
    &mut self, stream_id: u32, txid: u32,
    object_table: &ObjectTable, publications: &[persist::PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>>
```
Zero-style publication of objects, roots and size records (in every scheme,
new objects, roots and sizes are publications). Marks the publication
uncommitted and `records_published`, persists needed type layouts, then
(`transaction/persist.rs`): append all data records, `flush_data`,
`fence`, append one `TObjectPub` log entry per record, `flush_log`, then
`fence` unless the sink's `flush_orders_writes()` is true (file-backed: the
flush is a synchronous `msync`, already ordered). The fence keeps the commit
bit the LP sets in the last entry from reaching DAX or CXL media before the
other entries. Returns a marker per record. Under offset addressing a failure quarantines the
publication.

```rust
// transaction/state.rs
pub(crate) fn publish_commit_lp(
    &mut self, stream_id: u32, txid: u32, marker: PendingCommitLogEntry,
) -> Result<()>
pub(crate) fn publish_commit_lp_authority(&mut self, stream_id: u32, txid: u32,
    marker: PendingCommitLogEntry) -> Result<()>
pub(crate) fn finish_commit_lp_cleanup(&mut self, stream_id: u32)
```
`publish_commit_lp` = authority, then cleanup. Offset addressing calls the two
halves separately around reference relocation (`vm/libcalls.rs`).

`publish_commit_lp_authority` is the commit point. It computes
`has_pending_cleanup` (non-empty `pending_linear_undo_chunks` for the stream),
sets `CommitAttempted`, and calls
`StreamPublisher::publish_commit_lp_deferred_retirement`
(`transaction/persist.rs`): `mark_last_log_entry_committed` (sets bit 0
of `tx_meta` on the stream's last entry and rewrites it,
`vm/memory/tmemory/block_region.rs`), `flush_log_for`, `fence_for`. On
error the sink quarantines the uncertain commit, the phase becomes
`RecoveryRequired`, and image-log retirement is blocked. On success the lease
is marked `PendingCleanup` or `Reusable`, the phase becomes
`CommitAcknowledged`, the stream leaves `uncommitted_publication_streams`, and
the LP's log block is recorded in `committed_image_log_blocks`. After
acknowledgement that bookkeeping is infallible; the last step,
`CommitStaging::after_commit_lp`, is not (offsets commit the direct
publication the commit owns; the object table does nothing). Its error
leaves the phase `CommitAcknowledged`, so the single-version journal
quarantines the Store (2.3.5).

`finish_commit_lp_cleanup` is infallible. It hands the stream's undo chunks to
the runtime's claimed deferred cleanup (or keeps them in
`post_commit_linear_undo_chunks` if that fails), retries their retirement,
releases the claim so other Stores may retry, then calls
`retire_committed_image_logs` (2.5.4). Chunk retirement is best effort.

```rust
// transaction/state.rs
pub(crate) fn finish_tmemory_redo_install(&mut self, stream_id: u32)
```
Redo only. Call after every home of the transaction is installed and flushed.
It moves the stream's redo chunks into `pending_linear_undo_chunks` and runs
`finish_commit_lp_cleanup`, so they retire on the undo-chunk path.

```rust
// transaction/state.rs
pub(crate) fn quarantine_active_publication_for_recovery(&mut self) -> Result<()>
```
Sets `publication_recovery_required`, blocks image-log retirement, sets
`RecoveryRequired`, marks the binding, and clears the thread's current
transaction. Used for any failure whose outcome RAM rollback cannot express.

### 2.3.3 Driver order (single-version commit)

`transaction_commit_single_version_certified` (`vm/libcalls/single_version_commit.rs`):

1. Validate the staging's pending commit (`CommitStaging::validate_pending_commit`), then reads and writes. A commit with nothing durable ends without a
   publication.
2. `durable_publication_ids()` prepares the publication.
3. `rollback.mark_install_started()`; apply memory sizes.
4. `commit_staged_tmemory_records` (`single_version_commit.rs`). Zero/Undo: log
   every undo image, then write every home with `commit_range` (write, flush,
   fence per granule; durable backend at `vm/memory/tmemory.rs`). Redo:
   log every redo image; homes are returned as `RedoTMemoryInstalls`. Volatile
   memories are written directly.
5. Apply other staged records (globals, tables) in RAM.
6. Collect object work. Undo/Redo: `commit_object_payloads_into_with_homes`
   splits committed persistent objects into `home_updates` and new objects
   into publications. Zero: all become publications. The staging validates
   the commit (`CommitStaging::validate_commit`). Roots and tmemory sizes are
   appended as publications.
7. `publish_object_publications_before_commit_with_markers`.
8. `HomeAddressing::finalize_home_updates` turns the home updates into the
   addressing's durable home images, now that the publications of step 7
   have their records (offsets encode the words of the records this commit
   published; the object table has nothing to do). Then one object image per
   home update (`publish_object_image_before_commit`). These come after the
   publications, so the last image carries the commit point.
9. `install_homes_before_commit`. Undo: register the pre-images in the
   version store, `mark_irreversible_install()`, then `write_object_home` for
   every update. Redo: register the after-images, pending.
10. LP: `publish_transaction_commit_authority`; `at_commit_point` (stamp
    the version store's commit record). Test crash hooks sit just before and
    after the LP. The steps of `publish_transaction_commit_authority` that
    precede the durable commit operation (staging validation, relocation
    targets, the stream binding and sink) can still fail; such a failure is
    certainly not durable and is undone like any earlier one (2.3.5).
11. `finish_after_commit`. Redo: object homes through the version store (or
    directly without one), then tmemory homes, then
    `finish_tmemory_redo_install` or, while a pin holds an image,
    `defer_redo_retirement`. A failure quarantines ("transaction committed
    durably; redo installation requires recovery").
12. `note_home_updated` per update.
13. `install_committed_mapped_object_publications` (Zero-style object-table
    install). A failure after the LP quarantines.
14. `complete_commit_with_persistent_root_delta`, then best-effort GC
    observation. `clear_active` (`transaction/state.rs`) ends the
    publication and decides the lease (2.5.2).

If no image or record was logged, there is no LP, and the driver asserts that
no image was logged without a commit point.

### 2.3.4 Durable write and fence order per scheme

Notation: D = data record append, L = log entry append, F = flush, Fe = fence,
LP = commit bit + flush + fence.

| Scheme | Prepare | Commit point | Finish |
|---|---|---|---|
| Zero, objects | all D; F(data); Fe; all L (`TObjectPub`); F(log); Fe unless the flush orders writes (`flush_orders_writes()`: file-backed) | LP | object-table install; nothing durable |
| Zero/Undo, tmemory | per granule: D (undo); F; Fe; L (`TMemoryUndo`); F; Fe. Then per granule: home write; F; Fe | LP | defer and retire `LinearUndo` chunks; retire older image-only log blocks |
| Undo, objects | per object: D (before-image); F; Fe; L; F; Fe. Then per object: validated home write; F; Fe | LP | as tmemory undo |
| Redo, tmemory and objects | per image: D (after-image, `RedoLog` chunk); F; Fe; L (`RedoImage`); F; Fe | LP | object homes write; F; Fe; tmemory homes write; F; Fe; then retire `RedoLog` chunks |

Flushes write back only dirty 64-byte lines per backing file
(`block_region/dirty_lines.rs`, per `docs/shisoft/2026-11-15-logging-schemes-results.md`,
"Fixes" item 2).

### 2.3.5 RAM rollback: `CommitRollback`

`CommitRollback<S = SelectedLoggingScheme>` (`vm/libcalls/single_version_commit.rs`)
is a RAM journal captured before the commit (`CommitRollback::capture`, `single_version_commit.rs`). It saves the
old values of staged globals, tables, tmemory granules (`read_committed`) and
volatile objects, notes growth, and holds the scheme's `S::HomeCommit` (the
version-store entries the commit registered).

`finish_on_error` (`single_version_commit.rs`) first calls the scheme's
`abort_homes`, unless the commit point was attempted (the publication
requires recovery or its commit was acknowledged: the phase of 2.3.2, not a
flag of the journal), then decides the outcome of a failed commit:

| Condition | Result |
|---|---|
| Publication already requires recovery | Quarantine. |
| Commit acknowledged, or install started with growth or an irreversible install | Quarantine ("installation requires recovery"). |
| Install not started | Plain error; the transaction aborts. |
| Install started, reversible | Restore RAM (and tmemory homes by rewriting old bytes); quarantine if that fails. |

`mark_irreversible_install` is set by Undo before writing object
homes. A pre-LP failure after that point quarantines the Store: `abort_homes`
restores the written homes and flips their version-store entries where it
can, and recovery rolls back any home it could not from the undo image. It is
never a RAM-only abort.

This is a documented property of single-version Undo, in both addressing
modes (object table and persistent offsets; the MVCC terminal commit instead
restores the homes it wrote and flips their entries back, 2.3.6 step 4, so
its failure stays an in-process abort): after a failure before the commit
point of a commit that wrote object homes, the Store refuses to enter Wasm ("transaction
publication requires recovery"); the caller discards it and reopens, and
recovery restores the homes from the undo images. On persistent offsets the
quarantine is region-wide: a publication whose outcome needs recovery
(`BoundPublication::mark_recovery_required`) closes user admission and the
MVCC and optimistic certification authorities for every Store of the region
(`quarantine_direct_chain_publications`), so other Stores' transactions,
read-only ones included, fail ("durable persistent GC must be resumed before
mutation", "optimistic certification recovery required") until a reopen
recovers. Under the object table only the failing Store and new publications
stop. Zero and Redo write no object
home before the commit point, so their pre-LP failures stay in-process aborts
and the Store keeps running. Test:
`tests/transaction_offset_forward_chain.rs`
`durable_aborted_member_can_be_traversed_by_a_later_live_commit` (Undo branch).

### 2.3.6 The MVCC terminal commit

`drive_mvcc_terminal_commit` (`vm/libcalls/mvcc_commit.rs`) runs under every scheme. The
in-place part, `MvccInPlaceHomes` (`transaction/state/mvcc_in_place.rs`), is
empty unless the build's snapshots read the version store
(`SNAPSHOT_PINS_VERSION_STORE`) and the commit registers an object. Steps:

1. prepare, in the domains-lock window that appends the commit's pending MVCC
   versions: register every object written in place (Undo: a pre-image; Redo:
   a pending after-image) and every object with a store chain the commit
   publishes out of place;
2. before the commit point, after the linear-memory images and the object
   publications: turn the staged in-place updates into the addressing's
   durable home images (`finalize_mvcc_home_images`, calling
   `HomeAddressing::finalize_home_updates`; offsets encode the words of the
   records this commit published, the object table has nothing to do; under
   Redo the pending draft after-image registered at prepare is replaced,
   `HomeVersionStore::replace_pending_after_image`, which no reader can have
   seen), log each object's image (`install_mvcc_home_values`), then
   `MvccCommitSequence::write_homes_before_commit` (Undo writes the homes);
3. commit point; out-of-place entries move to their new records
   (`note_mvcc_home_versions`); the coordinator stamps the MVCC commit record;
   `MvccCommitSequence::publish_homes`;
4. abort before the commit point: restore every home whose write began, flip
   the entries back (`rollback_mvcc_home_values`), remove the pending
   versions;
5. commit point attempted, outcome unknown: quarantine; recovery decides.

Aborted births on offsets (rule B; design 2026-11-20, Phase 3c notes; model
`tests/transaction_gc_tla/aborted_births`). After step 4 a commit that
promoted an object may have left the object's birth record durable. That
birth is garbage, not history: no committed record names it, and local
handles are relocated only after a commit point, so no alias routes through
it. The abort forgets it from the direct-chain registry
(`DirectChain::forget_aborted_births`, called from the `abort_outcome` hook,
`abort_direct_chain_outcome`, while the commit still holds its admission), so
promoting the same object again is a new root and commits. Recovery drops
every orphan birth, a current member that is not committed, names no
predecessor and is no member's predecessor (`direct_chain_recovery`,
`DirectChain::prepare_recovered_state`), whether or not its object has
another root; the object's id may be allocated again after a reopen (the
allocation frontier counts committed records only), and its next promotion
is a root of its own. The GC capture scans the same topology, so a cycle
never selects the body and its seal retires it. An aborted member with a
predecessor (an aborted version of an existing object) is unchanged: it stays
as routing history. Before rule B the re-promotion was refused ("direct
append predecessor is not the certified tail") after writing a second durable
root, and a reopen then failed ("forked chain: multiple physical roots for
one object"). Tests: `offset_repromotion_tests` (Zero, Undo, Redo, with
and without MVCC; the every-fault-point test under MVCC). The direct-chain
registry counts both halves in every scheme on offsets
(`DirectChainCounters`: `aborted_births_forgotten` in
`forget_aborted_births`, `orphan_births_dropped` in the offsets' recovery
staging, `DirectRecoveryStaging::install_recovered_staging`, from the count
the recovered chain's install returns; Relaxed totals, neither on a
commit's path).
`direct_chain::RULE_B` (the addressing's `OUT_OF_PLACE_HISTORY_IN_RECORDS`)
selects them: the object table has no chains, applies no rule B, and its
counter set is zero-sized. Until 2026-11-23 the counts lived in the home
version store (`HomeStoreCounters`), so Zero, which has no store, reported
neither.

Linear memory under Redo logs its after-image before the commit point and is
installed after it, before the record is stamped (`force_complete_mvcc_commit`).
Fault points (`MvccCommitFaultPoint`) mark each step for tests.

## 2.4 Recovery entry points

### Classification

Recovery groups each stream's entries into runs with one txid. A run is
committed only if its last entry has the commit bit
(`vm/memory/tmemory/recovery.rs`). Undo images of uncommitted runs
become *loose* undo entries; committed ones become committed undo entries
(they set a per-granule *committed floor*). Redo images likewise
(`recovery.rs`). They feed `UndoMetadata`
(`vm/memory/tmemory/recovery/undo_recovery.rs`) through `note_pending`,
`note_committed`, `note_redo_pending`, `note_redo_committed`
(`recovery.rs`; control activation at
`recovery/control_activation.rs`). Object images
(`TStruct`/`TArray` domain) are kept apart from tmemory images.

### What each scheme's recovery guarantees

| Entry point | Location | Guarantee |
|---|---|---|
| Undo rollback (tmemory, Zero and Undo) | `UndoMetadata::materialize_region` / `materialize_backends`, `undo_recovery.rs` | For each loose undo image above its granule's committed floor, restore the before-image. A required image whose body is missing is an error. Committed undo bodies that are still live are validated. |
| Redo replay (tmemory) | `tmemory_redo_replays`, `recovery.rs`; `materialize_redo_region` / `materialize_redo_backends`, `undo_recovery.rs` | For each granule, take the newest committed redo image. Replay it only if its body is still live. A retired newest body means it was already installed; an older image is never replayed over it. Two committed images with one version is an error. |
| Object home repair (Undo and Redo) | `UndoMetadata::object_home_repairs`, `undo_recovery.rs`; `RecoveredRegion::object_home_repairs`, `recovery.rs`; `repair_object_homes`, `transaction/persist.rs` | Undo: per object, write the oldest uncommitted image above the committed floor over the home. Redo: write the newest committed image if its body is live. Both kinds in one store is an error. Each repair uses the same validated overwrite as a commit. |

Home repair runs before any object body is read, on every reopen path.
Two paths reach it, and the contract is the first:

- **The Store's reopen** of one file-backed or DAX region
  (`TxDurableLog::open_persistent_transition_for_runtime`,
  `open_file_backed_transition_for_runtime`, `transaction/persist.rs`) calls
  concrete functions under the region's operation lock:
  `recover_file_backed_region_snapshot` or `recover_dax_pmem_region_snapshot`
  (`vm/memory/tmemory/block_region.rs`), then the free function
  `repair_object_homes` on the region, then `has_live_image_chunks`. It
  calls no `TxDurableLogBackend` recovery member.
- **The trait members** (`TxDurableLogBackend::recover_region_snapshot`,
  `with_recovered_region_snapshot`, `repair_object_homes`) serve the
  adopted-log path: a retained cohort adopted from pending native regions
  (`from_pending_native_regions`, `transaction/persist/pending_recovery.rs`),
  which may be a region set. They also serve the test opener
  (`TransactionRegionRuntime::open_file_backed_for_test`,
  `transaction/region_runtime.rs`) and in-process snapshots: the control
  capture's linear-memory reconciliation (`persist/control_linear.rs`) and
  the GC paths that read records through `with_recovered_region_snapshot`. `DurableRegionLog<R>` implements them with the same
  region functions, so both paths repair the same homes.

A new region type is reached by a branch of the first path; implementing
the trait members alone does not make the Store reopen it (M04 4.7, case B).

Reopen also:
- seeds granule versions and the object image clock above every logged undo
  or redo version (`RecoveredRegion::tmemory_version_floor`,
  `recovery.rs`), so new images never fall below a committed floor;
- blocks image-log retirement if a loose undo image exists
  (`has_pending_undo_images`, `recovery.rs`; `store.rs`,
  `transaction/region_runtime.rs`; `block_image_log_retirement_at_reopen`,
  cleared at this runtime's first completed control retirement, 2.5);
- notes leftover image chunks if any `LinearUndo` or `RedoLog` chunk is live
  (`has_live_image_chunks`, `vm/memory/tmemory/block_region.rs`;
  `note_leftover_image_chunks`, `transaction/region_runtime.rs`; cleared the
  same way).

### Recovery under a selected seal (the recovery cut)

A selected control seal, the moving epoch's included, is the recovery
authority: recovery replays only the log entries after its cut
(`control_activation::recover_selected`, `vm/memory/tmemory/recovery/control_activation.rs`;
the streams the seal discharges are skipped and replay starts at the plan
cursor). Every image logged before the cut is dead for recovery, whether or
not its body is still live. Four rules rest on this:

- under Redo on offsets a control seal needs every committed image installed
  first (M03 3.4.7): an uninstalled image before the cut would be lost;
- the moving seal is the image floor of the moving epoch (design 2026-11-20
  rule (b)): an image logged before the move holds pre-move words and is
  never replayed into a moved home, also when its body was left live by a
  crashed process (model `inplace_offset_move`, `bad_no_cut_*`);
- control retirement may retire captured image chunks below the cut,
  leftovers of an earlier process included (M03 3.9);
- once the control retirement of a seal this runtime installed is done, the
  reopen flags stop holding commit-time retirement back (2.5): every
  leftover lies before that seal's cut (since 2026-11-22).

### Cut before or after the commit point

| Scheme | Crash before the commit point | Crash after it, before finish |
|---|---|---|
| Zero, objects | Run uncommitted; its publications are not winners. Old versions stay. | Committed publications are selected; the object table is rebuilt from the log. |
| Zero/Undo, tmemory | Homes may hold new bytes; undo rollback restores them. | Homes already hold new bytes; the committed floor suppresses older rollbacks; leftover undo chunks stay live and pause log retirement. |
| Undo, objects | Home repair writes the before-image. | Nothing to repair. |
| Redo | Homes untouched; loose redo images only raise the version floor. | Newest committed image with a live body is replayed into the home. |

## 2.5 Stream leases and image-log retirement

### 2.5.1 Types

```rust
// transaction/state.rs
pub(super) struct DurableLogSegmentLease {
    runtime: TransactionRegionRuntime,
    segment: Option<region_runtime::DurableLogSegment>,
    release: DurableLogSegmentRelease,
}
// transaction/state.rs
enum DurableLogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
// transaction/region_runtime.rs
pub(super) enum LogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
```

A lease starts `Reusable`. The first durable write makes it `Uncommitted`
(`mark_uncommitted`). A durable LP makes it `PendingCleanup` if the
stream has undo chunks to clean up, else `Reusable` (`mark_commit_lp`).
Dropping a lease releases it.

Release kinds map to the region runtime (`release_log_segment_reusable`,
`retire_log_segment_pending_cleanup`, `retire_log_segment`,
`transaction/region_runtime.rs`) and then to
`StreamShard::release` (`transaction/region_runtime/log_streams.rs`):

| Kind | Effect on the stream name |
|---|---|
| `Reusable` | Leaves the assignment. Not a cleanup candidate. The name is never issued again. |
| `PendingCleanup` | Leaves the assignment and becomes a retired cleanup candidate, unless cleanup already finished (`reclaim_on_release`). |
| `Uncommitted` | Leaves the assignment and becomes a retired cleanup candidate. |

Fresh names come from a monotonic issuer and are never reused
(`acquire_log_segment_for_permit`, `transaction/region_runtime.rs`).

### 2.5.2 `held_log_segment`: one stream per Store

`TransactionState::held_log_segment: Option<DurableLogSegmentLease>`
(`transaction/state.rs`) keeps a clean lease for the Store's next
transaction. The next publication takes it in `held_or_fresh_log_segment`
(`state.rs`) if it belongs to the same runtime, and binds it like a fresh name.
This keeps successive transactions in one stream and one data chunk instead of
a fresh 512 KiB chunk and log block each (fix `f97a44e03f`).

`ActivePublication::release_keeping_clean_lease` (`transaction/state.rs`),
called from `clear_active`, decides:

1. Phase `CommitAttempted` or `RecoveryRequired`: mark recovery required and
   fail.
2. A committed `PendingCleanup` lease whose undo-chunk cleanup already
   finished (`take_completed_cleanup`) becomes `Reusable`.
3. Phase `Prepared` or `CommitAcknowledged`, lease `Reusable`, and not
   image-only (`image_logged && !records_published`): keep the lease in
   `held_log_segment`.
4. Otherwise release it with its kind.

Suspended aborts always release (`release_log_segment_after_last_suspended_abort`). Changing the shared region runtime drops a held lease
(`set_shared_region_runtime`). Dropping the Store drops it.

Resulting behaviour per outcome:

| Outcome | Zero | Undo | Redo |
|---|---|---|---|
| Abort before any durable effect | kept | kept | kept |
| Abort after a durable effect | released (`Uncommitted`) | same | same |
| Commit with object/root/size records only | kept | kept (new objects only) | kept |
| Commit that updates committed objects | n/a (records) → kept | kept if its undo cleanup finished and it published records; else released (`PendingCleanup`, or image-only) | kept if it also published records; released if image-only |
| Commit with tmemory images | kept if cleanup finished and records were published; else released | same as Zero | released if image-only; kept if records too |
| Crash, quarantine | lease ends | same | same |

Image-only commits release on purpose. Their log block can be retired only
once a *later* stream of the Store commits (2.5.4), so they must move to newer
streams.

### 2.5.3 Binding a held or fresh lease

`prepare_active_publication` calls `prepare_publication_target`, then
`target.bind`, which reaches `bind_log_segment_for_permit` /
`bind_log_segment_admitted` (`transaction/region_runtime.rs`).
The result is a `DurableStreamBinding`:

- **Known**: the selected control seal captured this name in this scope; the
  stream continues.
- **BornUntrimmed** (kept): the name is at or above the selected birth floor,
  shares the issuer, and is unbound or bound to the same scope.
- Otherwise the old name leaves the assignment as a cleanup candidate
  (`retire_rebound`) and a fresh name is bound (`rebind_fresh`).

The block layer revalidates a cached data-chunk tail before each append and
starts a new chunk if GC retired or reused it (per the model README).

### 2.5.4 Image-log retirement: `retire_committed_image_logs`

```rust
// transaction/state.rs
fn retire_committed_image_logs(&mut self, stream_id: u32)
// transaction/persist.rs
pub(crate) fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool>
// vm/memory/tmemory/block_region.rs (region implementation)
```

Runs at the end of `finish_commit_lp_cleanup`, in every scheme. Steps:

1. Take this stream's LP block from `committed_image_log_blocks`.
2. Stop and clear `retirable_image_logs` if there is no shared runtime, if the
   log does not support in-place homes (volatile or multi-region), or, under
   Zero and Undo, if retirement is blocked.
3. Add `(stream, block)` to `retirable_image_logs`.
4. Wait (return) if any undo chunk is pending or post-commit in this state, or
   the runtime has deferred or leftover image chunks
   (`image_chunks_outstanding`, `transaction/region_runtime.rs`).
5. Wait if a control capture is in progress (`image_log_retirement_window`
   returns `None`).
6. Keep the newest stream. For every older one: skip it if it is below the
   seal's birth floor (persistent GC owns it), else call
   `retire_committed_image_log_block`, best effort.

The region retires the block only if (`block_region.rs`): it is a
live one-block `Log` chunk owned by the stream; its header has
`block_seq == 0` and no next block; its last entry has the commit bit; every
entry has a valid CRC and role `TMemoryUndo` or `RedoImage`; and no entry's
data chunk is still live at its logged generation. Object publications are
never retired here; under Zero they stay for persistent GC.

Guards, each required by `docs/shisoft/logging-retirement-model/README.md`:

| Guard | Applies to | Code |
|---|---|---|
| Keep newest committed stream (names never reissued) | all | step 6 |
| Block once an uncommitted undo image may exist | Zero, Undo | step 2; `block_image_log_retirement` (failure origin, never cleared), set at LP failure, quarantine, `clear_active` with uncommitted streams (`state.rs`); `block_image_log_retirement_at_reopen` (reopen origin), set at reopen with loose undo images and cleared by `reopen_leftovers_discharged` |
| Wait for outstanding image chunks | all (needed by Redo) | step 4; the leftover part (`note_leftover_image_chunks`, set at reopen) is cleared by `reopen_leftovers_discharged` |
| Leave seal-captured streams to GC; pause during capture | every build that runs a control capture (Zero; Undo and Redo on offsets, `derived::CONTROL_CAPTURE_RUNS`) | steps 5-6 |

**Reopen flags end at this runtime's first completed control retirement**
(2026-11-22). When the control retirement cursor reports done, its caller
calls `TransactionRegionRuntime::reopen_leftovers_discharged`: the cycle's
`PagedPostmark::ControlRetire` step (`T/state.rs`) and the moving retirement
(`resume_direct_moving_sources`, `T/state/direct_moving_gc.rs`). Both
cursors retire under a seal this runtime has just installed, captured over
the reopened storage; a quiescent capture records every application stream
with anything in the log as abandoned, and recovery under that seal (or a
later one, which captures the same streams) skips discharged streams
(`control_activation::recover_selected`). A leftover image can then neither
be replayed nor rolled back, whether or not its chunk was retired, so the
leftover flag and the reopen origin of the block are cleared; the failure
origin stays (a failed commit of this runtime may be later than any seal).
The logging-retirement model checks it (`--seal-cut --clear retire`) and
shows the early clears unsafe (`reopen`, `capture`, `uncovered`). A build
that runs no control capture (Undo and Redo on the object table,
`derived::CONTROL_CAPTURE_RUNS`) never clears them.

Under Redo, cleanup runs twice: at the LP (in `publish_commit_lp`) and after
install (`finish_tmemory_redo_install`). The first call consumes the LP block,
so retirement of older blocks happens at the commit point, before installs.
The current block is the newest and is kept.

A scheme appends every image (linear memory and in-place objects) to one
data stream, `LoggingScheme::IMAGE_LOG`, so a region holds image chunks of one
kind: `LinearUndo` (stream tag `0x8000_0000`) under Zero and Undo, `RedoLog`
(`0xC000_0000`) under Redo. The control protocol of offset builds (capture
inventory, append policy, control reservation, control retirement) tracks
them as the stream's linear data role (`undo_chunks`, the captured "undo"
data floors) through `logging::IMAGE_LOG_STREAM_TAG` and
`IMAGE_LOG_BLOCK_KIND`; the append policy refuses the other linear role
(`UNUSED_IMAGE_LOG_ROLE`). For Zero and Undo these are the constants the
code used before.

### 2.5.5 TLA+ model: `tests/transaction_gc_tla/worker_stream_lease`

`WorkerStreamLease.tla` models workers that hold a lease across transactions.
Actions: `Begin`, `Effect`, `Commit(w, cleanup)`, `Abort`, `Capture`, `Crash`
(`WorkerStreamLease.tla`). `Commit(w, TRUE)` stands for every commit
that releases its lease (pending cleanup or image-only). Bounds: two workers,
two regions, names 1-8, five transactions, one capture and seal, one crash.

Invariants: `Authority`, `ScopeStable`, `NoReissue`, `NoReuseDirty`,
`UniqueLease` (together `Safe`), and `FreshOnlyWhenForced`.

| Config | Expected | Recorded result (`evidence/checks.json`) |
|---|---|---|
| `safe.cfg` | `Safe` and `FreshOnlyWhenForced` hold | pass, 4,679,062 distinct states |
| `release_always_safe.cfg` | old policy is safe | pass |
| `release_always.cfg` | violates `FreshOnlyWhenForced` (the regression) | violation found |
| `skip_rebind_authority.cfg` | no bind violates `Authority` | violation found |
| `skip_rebind_scope.cfg` | ... and `ScopeStable` | violation found |
| `hold_dirty.cfg` | holding after an abort with effects violates `NoReuseDirty` | violation found |
| `known_continuation_witness.cfg`, `shared_stream_witness.cfg` | witnesses | reachable |

Run `./check.py`; it writes `evidence/`. The model abstracts the seal and does
not model log or chunk retirement inside a held stream.

## 2.6 Scheme comparison

| | Zero | Undo | Redo |
|---|---|---|---|
| Cargo feature | none | `transaction-logging-undo` | `transaction-logging-redo` |
| Manifest bits 4-5 | 0 | 1 | 2 |
| Object data lives in | new out-of-place versions | first committed record (home), overwritten | home, overwritten after commit |
| Tmemory | undo, in place | undo, in place | redo, installed after commit |
| Logged before commit | object/root/size records; tmemory before-images | records of new objects; before-images of objects and tmemory | records of new objects; after-images of objects and tmemory |
| Homes written | tmemory before LP | before LP | after LP |
| Commit point | commit bit on the last entry | same | same |
| Recovery, uncommitted | ignore records; roll back tmemory | roll back tmemory and object homes | nothing (raise version floor) |
| Recovery, committed | select winners | nothing | replay newest committed image with a live body |
| Cleanup | object table install; retire undo chunks; GC reclaims records | retire undo chunks | install, then retire redo chunks |
| Log blocks retired at commit | image-only blocks | image-only blocks | image-only blocks |
| Retirement guards | newest, block, seal, outstanding | newest, block, outstanding; seal on offsets | newest, outstanding; seal on offsets |
| Lease kept after object commit | yes | yes once undo cleanup finished, unless image-only | yes unless image-only |
| Visibility | single-version, MVCC | single-version, MVCC (6a) | single-version, MVCC (6b) |
| Addressing | object table, offset | object table, offset (one home record per object) | object table, offset (one home record per object) |
| Concurrency control | all | all (OCC/TO: validated home reads) | all (OCC/TO: validated home reads) |
| Collector | all | all (default reference) | all (default reference) |
| GC on objects | control capture every cycle: object table copies survivors (`Compacting`) or witnesses them in place (`NonMoving`); offsets witness them in place | object table: whole dead chunks, then one quiescent mixed-chunk compaction (`Compacting`), no control capture; offsets: control capture with in-place witnesses, no compaction (M03 3.4.7) | same as Undo |
| Formats | roles 0-2, kinds 0-4 | same | adds log role 3, data role 4, block kind 5, stream tag `0xC000_0000` |

## 2.7 Adding a variant: logging scheme

Every place a new scheme must be named or registered, in the order that
keeps the tree compiling, then the design steps a scheme cannot skip. Paths
without a prefix are relative to `crates/wasmtime/src/runtime/`. Steps marked
*optional* are needed only for the reason given. The contract of each item
is in its `///` docs (`LoggingScheme`, `CommitSequence`,
`MvccCommitSequence`).

**Registration**

1. **Scheme type.** `transaction/logging/mod.rs`: a unit type and
   `impl LoggingScheme` for it: `KIND`, `NAME` (`#[cfg(test)]`), `MANIFEST_BITS`,
   `IN_PLACE_OBJECTS`, `HOMES_AFTER_COMMIT`, `ACCEPTS_REDO_RECORDS`, the
   `VersionStore` type, and the four required hooks `stage_object_payloads`,
   `publish_object_image`, `prepare_tmemory_image` and
   `publish_tmemory_image` with `TMemoryImage` and `IMAGE_LOG` (the
   `undo_image_hooks!` macro gives all but `stage_object_payloads` for an
   undo-image scheme). Override a
   derived constant (`IMAGE_RETIREMENT_NEEDS_FLOORS`, `CERTIFIED_COPY_ALLOWED`,
   `GC_CONTROL_CAPTURE`) only where it really differs. In
   `transaction/logging/mvcc.rs` (MVCC builds), `impl MvccLoggingScheme`
   (`undo_image_mvcc_hooks!` for an undo-image scheme).
2. **Selection.** `transaction/logging/mod.rs`: an arm for the new feature
   in the `cfg_select!` that defines `SelectedLoggingScheme` (before the
   `_` arm, which is Zero), and the new pairs in its first arm, which
   rejects two schemes with `compile_error!` (first match wins). Check the `IMAGE_LOG_STREAM_TAG`
   assert there if the scheme logs a new image kind.
3. **Public identity.** `transaction/logging/mod.rs`: a
   `TransactionLoggingScheme` variant and its arms in `in_place_objects`,
   `gc_control_capture`, `homes_after_commit`, `manifest_bits`,
   `version_store` and `from_manifest_bits`. Code 3 (`0x30`) is the only free
   value of bits 4-5; extend the round trip in `transaction/logging/tests.rs`.
4. **Commit sequences.** `impl CommitSequence` with its `HomeCommit` type (its
   only required member; the four hooks `install_homes_before_commit`,
   `at_commit_point`, `finish_after_commit` and
   `abort_homes` have no-op defaults) in
   `vm/libcalls/single_version_commit/commit_sequence/<name>.rs` (declared in
   `commit_sequence.rs`), and `impl MvccCommitSequence` in
   `vm/libcalls/mvcc_commit/mvcc_commit_sequence/<name>.rs` (declared in
   `mvcc_commit_sequence.rs`; both hooks, `write_homes_before_commit` and
   `publish_homes`, are provided). Zero takes every default.
5. **Cargo feature.** `crates/wasmtime/Cargo.toml`:
   `transaction-logging-<name> = ["transaction", …]`; decide whether it
   enables `transaction-gc-reference` (Undo and Redo do: the default
   collector of in-place homes). Root `Cargo.toml`: the passthrough
   `transaction-logging-<name> = ["transaction", "wasmtime/transaction-logging-<name>"]`
   (as `-undo` and `-redo` have), so the CLI and the root integration tests
   select it by its own name.
6. **Build-script check.** `crates/wasmtime/build.rs`: the `LOGGING` list
   and the message of `check_transaction_component_selection` (at most one
   primary scheme).
7. **Version store.** Name an existing store or add one (M06 6.9). The
   const assert at the end of `transaction/version_store.rs` maps each scheme
   to its store kind: extend it.
8. **Const-assert pins and two-valued tests.** Derived constants pinned to
   the logging features: `IN_PLACE_FEATURES` and the pins in
   `transaction/components/derived.rs`; every pin in
   `transaction/version_store.rs`; `RECLAIM_NEEDS_QUIESCENCE`
   (`transaction/gc_step.rs`). Review each pinned constant, in those files
   and in `transaction/concurrency/mod.rs`: a pin names today's features, so
   a new scheme either extends the expression or fails the build there;
   decide which value the constant must take for the new scheme, not only
   which expression compiles. Several constants combine the scheme's facts
   with the addressing (`HOMES_NEED_IN_PLACE_LOG`, `IN_PLACE_COMPACTION`,
   `CONTROL_CAPTURE_RUNS`, `GC_CERTIFIES_PAYLOAD`, `IMMUTABLE_VERSION_RECORDS`):
   check their offset arm too, and the two-valued addressing tests a scheme's
   paths meet (`SELECTED_IS_OFFSET`, `KIND == PersistentOffset`,
   `is_object_table` in `transaction/collector.rs`; M04 4.10, step 7).
9. **`TransactionBuildComponents`.** `compiled()` reads `KIND` and
   `validate()` compares it (`transaction/components.rs`): no edit. Extend the
   scheme list of `requirements_reject_other_builds_without_silent_substitution`
   (`transaction/components/tests.rs`).
10. **Compatibility matrix.** `transaction/components/compatibility.rs`
    reads the facts (rules 1-5) and `default_collector`: no edit unless the
    scheme needs a new rule (then document it in M00 0.3). Add the variant to
    `SCHEMES` in `transaction/components/compatibility_golden.rs`, add a
    section per recorded build row of the new feature to
    `compatibility_golden.txt` and regenerate the others, and extend
    `transaction/components/compatibility/tests.rs`.
11. **Tests.** In-place schemes share the test modules declared in
    `transaction/mod.rs` under `any(feature = "transaction-logging-undo",
    feature = "transaction-logging-redo")` (`in_place_home_tests`,
    `in_place_gc_tests`, `in_place_mvcc_tests`, `in_place_occ_tests`,
    `in_place_offset_tests`, …): add the feature to each list that applies,
    or a scheme-only module as `in_place_mvcc_redo_tests` is. Also
    `transaction/restart_undo_tests.rs` and the Optane crash tests
    (`transaction/optane_home_recovery_tests.rs`).
12. **Benchmark and scripts.** `NAME` (`#[cfg(test)]`) is the benchmark label
    (`compiled_logging_scheme_name`, `transaction/benchmark/config.rs`).
    `scripts/transaction-cc-bench.py` (`LOGGING_SCHEMES`, the `--logging`
    choices). *Optional:* a row of the build server's check list.
13. **Manual.** 2.2, 2.6 and this section, M00 0.1, 0.3 and 0.4, and M06.

**Design steps**

14. **Formats.** Log roles (2 bits) and data-stream tags (2 bits) are full.
    A new image kind needs a new encoding or must reuse an existing one; gate
    new codes so other builds fail closed, as `ACCEPTS_REDO_RECORDS` does.
15. **Hooks.** Keep the shared commit point as the single durable decision;
    mark irreversible pre-commit installs with
    `CommitRollback::mark_irreversible_install`.
16. **Recovery.** Classify the new entries in `vm/memory/tmemory/recovery.rs`
    and `vm/memory/tmemory/recovery/control_activation.rs`, add a materializer
    beside `UndoMetadata` (`vm/memory/tmemory/recovery/undo_recovery.rs`), and
    make home repair run on every reopen path. Seed version floors.
17. **Cleanup and retirement.** Decide how image chunks retire and which
    retirement guards apply. Re-run `docs/shisoft/logging-retirement-model/model.py`.
18. **Leases.** Check `release_keeping_clean_lease` and the cleanup rule; if
    the scheme holds a lease through pending cleanup, extend the TLA+ model
    (`tests/transaction_gc_tla/worker_stream_lease`) first.

## 2.8 Tests and models

| Test or model | Location | Covers |
|---|---|---|
| Manifest round trip | `transaction/logging/tests.rs` | bits |
| Component rules | `transaction/components/compatibility/tests.rs`, `compatibility_golden.rs` | Zero accepts all, in-place rejections, the recorded table |
| Component matrix | `transaction/components/tests.rs` | scheme × collector |
| Manifest tag swap | `transaction/durable_gc_integration_tests/reference.rs` | stored scheme bits |
| In-place vs versioned update | `transaction/in_place_home_tests.rs` | home use per scheme |
| Object update under every cut | `in_place_home_tests.rs` | two-field atomicity, with and without restart |
| Persistent GC around homes | `in_place_home_tests.rs` | homes not copied, repaired on reopen |
| Object + memory under every cut | `in_place_home_tests.rs` | one commit point for both |
| Tmemory restart rollback | `transaction/restart_undo_tests.rs` | version floors after restart |
| Tmemory cuts | `restart_undo_tests.rs` | two-granule atomicity |
| Crash right after the LP | `restart_undo_tests.rs` | Redo replay |
| Cuts while retiring logs | `restart_undo_tests.rs` | log retirement under cuts |
| Optane crash before/after LP | `transaction/optane_home_recovery_tests.rs` | real fsdax home repair and replay |
| Post-LP undo retirement failure | `transaction/persist.rs` | LP success stands |
| Pre-LP failure retires the segment | `transaction/tests.rs` | `Uncommitted` release |
| Same stream across transactions | `transaction/tests.rs` | held lease |
| Stream allocator | `transaction/region_runtime/stream_allocator_tests.rs` | names, Known/BornUntrimmed, rebind |
| Retirement guards | `docs/shisoft/logging-retirement-model/` | placement and guards per scheme |
| Lease lifecycle | `tests/transaction_gc_tla/worker_stream_lease/` | 2.5.5 |

Crash tests use the hooks `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` and
`WASMTIME_TX_CRASH_AFTER_COMMIT_LP` (`vm/libcalls.rs`). Recorded
results: `docs/shisoft/2026-11-15-logging-schemes-results.md`.

## 2.9 Known limits

- **One scheme per build.** A store written under one scheme cannot be opened
  by another build.
- **In-place restrictions.** Undo and Redo need an addressing whose homes may
  be overwritten in place (rule 2, `MUTABLE_HOMES`): the object table and
  offsets both qualify (offsets: one home record per object). They
  accept every concurrency-control policy; under optimistic validation and
  timestamp ordering, single-version, every mapped home read is a validated
  copy (not optimised). Both accept MVCC (Undo 6a, Redo 6b; under
  Redo a long snapshot keeps committed images out of their homes and their
  redo chunks in the log, M06 6.4). Every collector is accepted.
- **Silent fallback.** Under Undo or Redo, volatile logs, and multi-region
  logs under object-table addressing, publish object versions as Zero does;
  tmemory still follows the scheme. Under offsets a durable log that cannot
  overwrite homes fails the commit instead ("in-place object homes on this
  addressing need a log that overwrites homes in place",
  `derived::HOMES_NEED_IN_PLACE_LOG`, read by
  `commit_object_payloads_into_with_homes`).
- **Fixed record size.** An in-place update must keep the record length.
- **GC.** In-place stores on the object table reclaim whole dead chunks, then
  (`Compacting`) run one quiescent mixed-chunk compaction
  (`PagedPostmark::InPlaceCompact`) under a single attached Store, or
  (`NonMoving`) leave mixed chunks. They run no control capture, so a chunk
  holding a committed root record is never retired
  (`chunk_contains_retained_records`, M03 3.4.7). In-place stores on offsets
  run no compaction (`derived::IN_PLACE_COMPACTION` is false) but do run the
  control capture, with in-place witnesses (`derived::CONTROL_CAPTURE_RUNS`,
  from the format's `GC_CHAIN_MEMBERS`); dead bodies retire under
  `ControlRetire` (M03 3.4.7).
- **Image-only commits take a fresh stream each, by design.** Their blocks
  retire once a later stream commits.
- **Undo commits whose cleanup is still pending take a fresh stream.** A
  commit keeps its lease once its undo-chunk cleanup finished
  (`take_completed_cleanup`); a pending cleanup releases it (`PendingCleanup`).
- **Retirement switches off for the rest of the runtime** after a possible
  uncommitted undo image of a failed commit in this runtime (the failure
  origin of the block is never cleared, `transaction/region_runtime.rs`).
- **After a crash, retirement waits until the first completed cycle.** A
  possible uncommitted undo image or a live image chunk found at reopen holds
  commit-time retirement back. Recovery resolves those images but does not
  retire them; the next completed persistent GC cycle does (its capture
  takes the leftover's stream and `ControlRetire` retires the chunk and the
  image-log blocks the commits kept meanwhile), and the end of its control
  retirement clears both reopen flags, so retirement resumes in the same
  process (2.5, since 2026-11-22). Between the reopen and that cycle each
  commit keeps its image-log block. Where no control capture runs (Undo and
  Redo on the object table) no seal clears the flags: they last for the
  process, as before (test `in_place_offset_tests::leftover`;
  design 2026-11-20, Phase 5 notes and the 2026-11-22 paragraph).
- **Tmemory on native object storage.** `CheckedModule` rejects modules with
  tmemory on native (Optane/CXL) object storage (`transaction/reopen.rs`);
  this is not scheme-specific.
- **Commit cost.** On Optane all three schemes cost about 2.1 ms per commit,
  dominated by region-wide allocator work
  (`docs/shisoft/2026-11-15-logging-schemes-results.md`).

## 2.10 Open questions

1. **Redo retirement timing.** Under Redo, `retire_committed_image_logs` runs at
   the LP, before installs, and its `outstanding` check ignores
   `pending_redo_chunks`. It looks safe because the current block is the
   newest and is kept. The model orders retirement after install; confirm the
   two agree.
2. **Pending undo images on every reopen path.** `store.rs` and the test
   opener block retirement when recovery finds loose undo images. The native
   PMEM path in `transaction/persist.rs` notes leftover chunks; whether it
   also blocks retirement for loose images is not traced.
3. **No direct unit test** asserts that image-only or `PendingCleanup` commits
   release the lease. Only the model (`release_after_cleanup`, `hold_pending`
   controls) and `tests.rs` (lease kept) cover the rule.

Resolved since the first edition: the object-publication path fences its log
entries before the commit LP where a flush does not order writes
(`flush_orders_writes`); Undo keeps its lease when commit cleanup already
finished (`take_completed_cleanup`); the `LoggingScheme` trait exists (2.2).
