> Part of the [component interface manual](00-overview.md). Describes commit `51100ce5e6`; passages marked **changing** are affected by the freeze changes listed in the overview (0.5).

# 2. Durability logging schemes and transaction publication

Commit `51100ce5e6` (worktree `.worktrees/logging-schemes-2026-11-14`). Paths
are relative to `crates/wasmtime/src/runtime/` unless they start with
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
concurrency-control policies (`TransactionConcurrencyControl` +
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
| `trait CommitSequence: LoggingScheme` (install and finish hooks; needs VM types; single-version builds only, `not(transaction-mvcc)`) | `vm/libcalls.rs`, beside `transaction_commit_single_version_certified` |
| Version store facts (`type VersionStore`) | `transaction/version_store.rs` |
| Cross-component rules | `transaction/components/compatibility.rs` |
| `enum TransactionLoggingScheme { Zero, Undo, Redo }` (public identity) | `transaction/logging/mod.rs` |
| Mutual-exclusion `compile_error!` | `transaction/logging/mod.rs` |
| Cargo features | `crates/wasmtime/Cargo.toml:187-188` |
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
    const NAME: &'static str;                  // "zero" | "undo" | "redo"
    const MANIFEST_BITS: u8;                   // Zero 0, Undo 0x10, Redo 0x20
    const IN_PLACE_OBJECTS: bool;              // Undo, Redo
    const HOMES_AFTER_COMMIT: bool;            // Redo
    const ACCEPTS_REDO_RECORDS: bool;          // Redo
    const IMAGE_RETIREMENT_NEEDS_FLOORS: bool = !Self::HOMES_AFTER_COMMIT;
    const CERTIFIED_COPY_ALLOWED: bool = !Self::IN_PLACE_OBJECTS;
    type VersionStore: VersionStore;           // NoVersionStore | PreImageStore | DelayedInstallStore
    const VERSION_STORE: VersionStoreKind = <Self::VersionStore as VersionStore>::KIND;

    // prepare (before the commit point)
    fn stage_object_payloads(state: &mut TransactionState, object_table: &mut ObjectTable,
                             publications: &mut Vec<PendingPublication>,
                             home_updates: &mut Vec<ObjectHomeUpdate>) -> Result<()>;
    fn publish_object_image(state: &mut TransactionState, stream_id: u32, txid: u32,
                            update: &ObjectHomeUpdate, version: u32) -> Result<PendingCommitLogEntry>;
    type TMemoryImage;                         // PendingGranuleUndo (Zero, Undo) | PendingGranuleRedo (Redo)
    fn prepare_tmemory_image(tmemory: &TMemory, owner_instance: Option<u32>, memory_index: u32,
                             granule_index: u64, bytes: &[u8]) -> Result<Self::TMemoryImage>;
    fn publish_tmemory_image(state: &mut TransactionState, stream_id: u32, txid: u32,
                             image: &Self::TMemoryImage) -> Result<PendingCommitLogEntry>;
}

// vm/libcalls.rs: steps that need the VM store and the commit's undo guard
#[cfg(not(feature = "transaction-mvcc"))]
trait CommitSequence: LoggingScheme {
    fn install_homes_before_commit(store: &mut dyn VMStore, stream_id: u32, txid: u32,
                                   home_updates: &[ObjectHomeUpdate],
                                   undo: &mut CommitUndo) -> Result<()>;   // Undo; default no-op
    fn finish_after_commit(store: &mut dyn VMStore, stream_id: u32, txid: u32,
                           redo_installs: RedoTMemoryInstalls,
                           home_updates: &[ObjectHomeUpdate],
                           undo: &mut CommitUndo) -> Result<()>;   // default: tmemory installs; Redo: homes too
}
```

Contracts:

- The constants state a scheme's properties, and these production decisions
  read them through `SelectedLoggingScheme`: home updates in the commit
  driver, the paged-GC control-capture gate and the mixed cleaner's start
  phase (`CERTIFIED_COPY_ALLOWED`), image-log retirement floors
  (`IMAGE_RETIREMENT_NEEDS_FLOORS`), the Redo record-format switch
  (`ACCEPTS_REDO_RECORDS`, as `REDO_FORMAT` in `vm/memory/tmemory/durable_log.rs`),
  the manifest bits, the build report (`KIND`) and the benchmark label (`NAME`).
  They are not yet the only place: shared code still selects scheme-specific
  steps with `cfg(feature = "transaction-logging-undo" / "-redo")`, about 110
  non-test sites at the consolidation (interface audit, Appendix A), mostly the
  commit sequence in `vm/libcalls.rs` and the version-store wiring in the
  region runtime and object heap. New shared code should branch on the
  version-store constants (`version_store.rs`) instead.
- `stage_object_payloads` produces new-version publications (Zero) or home
  updates (Undo, Redo). For in-place schemes it calls
  `commit_object_payloads_into_with_homes`, which still falls back to
  publications on logs without in-place homes (see below).
- `publish_object_image` and `publish_tmemory_image` log an image before the
  commit point and return its marker; the last marker carries the commit bit.
  Zero has no in-place object homes, so its `publish_object_image` is never
  reached; it shares the undo path its linear memory uses.
- `install_homes_before_commit` runs after every image is durable and before
  the commit point. Undo writes the homes and marks the install irreversible
  in `CommitUndo`.
- `finish_after_commit` runs only after a durable commit point. It installs
  committed linear memory (empty except under Redo) and, for Redo, the object
  homes. A failure quarantines the publication for recovery.

### Enum methods

The public enum keeps its methods for code that must name a scheme other than
the compiled one (reading a manifest, tests):

```rust
pub const fn compiled() -> Self                              // SelectedLoggingScheme::KIND
pub(crate) const fn in_place_objects(self) -> bool           // the variant's IN_PLACE_OBJECTS
pub(crate) const fn memory_homes_after_commit(self) -> bool  // the variant's HOMES_AFTER_COMMIT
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
block kind 5 (`:67`), log role 3 (`:479`) and data role 4 (`:775`).

### Restrictions (the compatibility matrix)

The rules that combine the logging scheme with another component live in
`transaction/components/compatibility.rs`, not in the scheme. Zero accepts
every combination. For in-place homes (Undo, Redo) the matrix reads each
component's own facts:

| Rule | Rejected | Facts read |
|---|---|---|
| MVCC needs a version store that serves snapshots: **Undo (6a) and Redo (6b) accepted** | none of the compiled schemes (Zero needs no store) | visibility `MULTIVERSION`; version store `SERVES_SNAPSHOTS` |
| Object-table addressing | `TransactionAddressingMode::PersistentOffset` | addressing `MUTABLE_HOMES` (direct offsets keep version chains) |
| Lock-based concurrency control | `OptimisticValidation`, `TimestampOrdering` | CC `READS_EXCLUDE_COMMITTER` (single-version), `HOLDS_WRITES_THROUGH_PUBLISH` (MVCC, R10) |
| Interleaved marking needs a store that reproduces E (per GC call) | none today | version store `SERVES_GC_E_VIEW` |

Every collector is accepted with every scheme: the concurrent markers read E
through the version store. Reference is only the default
(`compatibility::default_collector`). Accepted lock-based policies in the
tests: `LockBased`, `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`,
`WaitDie` (`transaction/components/compatibility/tests.rs`). The recorded
accept/reject table, with exact error text, is
`transaction/components/compatibility_golden.txt`.

Call sites: `TransactionComponentConfig::validate` (`transaction/components.rs`,
for the requested build), `CheckedModule::with_storage_backend`
(`transaction/reopen.rs`, for the compiled build) and, per GC call,
`compatibility::validate_gc`. Error messages name the scheme with `{:?}`.

### Fallback for logs without in-place homes

`TxDurableLog::supports_in_place_object_homes()` (`transaction/persist.rs:1496`)
is true only for a non-volatile backend whose `TxDurableLogBackend` says so.
`DurableRegionLog<R>` (single-region native log, file-backed or DAX) returns
true (`transaction/persist.rs:3784`). The trait default is false
(`:831`). When it is false, `commit_object_payloads_into_with_homes`
(`transaction/state.rs:5613`) produces no home updates, and objects are
published as new versions, as in Zero. Tmemory still uses the compiled scheme.
This is a silent fallback, not a setup error.

## 2.3 The commit sequence: prepare, commit point, finish

### Where it is defined

The scheme-specific steps are the hooks of `LoggingScheme` and
`CommitSequence` (2.2). The drivers call them through `SelectedLoggingScheme`.
They are not yet free of scheme branches: the commit-point steps
(`mark_lp_attempted` for Undo and Redo, `publish_homes` for Undo,
`commit_redo_homes` for Redo), the per-scheme fields of `CommitUndo` and the
Redo tmemory install (`install_redo_tmemory_after_commit_point`) are still
selected with `cfg` in `vm/libcalls.rs` and `vm/libcalls/single_version_commit.rs`
(planned: commit-point hooks on `CommitSequence`, audit B2).

- `transaction_commit_single_version_certified` (`vm/libcalls.rs`): the
  single-version commit. Order: tmemory images
  (`commit_staged_tmemory_records`, using `prepare_tmemory_image` /
  `publish_tmemory_image`); `stage_object_payloads`; new-version
  publications; one `publish_object_image` per home update;
  `install_homes_before_commit`; **the shared commit point**
  (`publish_transaction_commit_authority`); `finish_after_commit`.
- `commit_tmemory_owned_inner` (`transaction/state.rs`, used by tests and
  benchmark kernels): a linear-memory-only commit. It uses the tmemory hooks
  and orders the home writes by `HOMES_AFTER_COMMIT`.
- The MVCC terminal commit (`vm/libcalls.rs`) runs under every scheme and
  calls the in-place steps of `vm/libcalls/mvcc_commit_sequence.rs` in every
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

`ActivePublication` (`transaction/state.rs:762`) is the one publication route
of a transaction. It holds the transaction id, an optional stream lease, a
`BoundPublication` binding, a phase, and two flags:

- `image_logged`: an undo or redo image was logged;
- `records_published`: object, root or size records were published.

`PublicationPhase` (`transaction/state.rs:776`):

| Phase | Entered by | Meaning |
|---|---|---|
| `Prepared` | `prepare_active_publication` | Bound; no durable effect yet. |
| `EffectsStarted` | `mark_uncommitted` on the first image or record write | Durable uncommitted state may exist. |
| `CommitAttempted` | `publish_commit_lp_authority`, just before the LP | Outcome unknown until the LP returns. |
| `CommitAcknowledged` | `mark_commit_lp` after a durable LP | Committed. |
| `RecoveryRequired` | LP error, or `quarantine_active_publication_for_recovery` | Store must be discarded and recovered. |

`CommitAttempted` and `RecoveryRequired` are sticky. In those phases every
further publication call fails, `release` fails, and `Drop` marks the binding
recovery-required (`transaction/state.rs:839-850`). The unwind checkpoint
treats `CommitAttempted`, `CommitAcknowledged` and `RecoveryRequired` as
protected (`transaction/state/unwind.rs:15`).

### 2.3.2 Steps and their contracts

All publish methods require that `(stream_id, txid)` equal the prepared
binding, that the binding belongs to the current thread's active transaction,
and that the phase is not `CommitAttempted` or `RecoveryRequired`
(`publication_binding`, `transaction/state.rs:2074`).

```rust
// transaction/state.rs:2000
pub(crate) fn prepare_active_publication(&mut self) -> Result<()>
pub(crate) fn durable_publication_ids(&mut self) -> Result<(u32, u32)>   // :2068
```
Prepare once per transaction, before any durable write. It takes the held
lease or a fresh one, binds it (2.5.3), and stores `ActivePublication` in
`Prepared`. Repeated calls are no-ops. Without a shared region runtime it
prepares a volatile publication with no lease.

```rust
// transaction/state.rs:2408
pub(crate) fn publish_tmemory_undo_before_in_place_write(
    &mut self, stream_id: u32, txid: u32, undo: &PendingGranuleUndo,
) -> Result<PendingCommitLogEntry>
```
Log one before-image. Marks the publication uncommitted and `image_logged`,
adds the stream to `uncommitted_publication_streams`, and records the image's
chunk in `pending_linear_undo_chunks`. Durable order
(`transaction/persist.rs:4110`): data record in the `TMemoryUndo` data stream
(a `LinearUndo` chunk), `flush_data`, `fence`, log entry with role
`TMemoryUndo`, `flush_log`, `fence`. Contract: on return the image is durable,
so the caller may overwrite the home.

```rust
// transaction/state.rs:2436
pub(crate) fn publish_tmemory_redo_before_commit(
    &mut self, stream_id: u32, txid: u32, redo: &persist::PendingGranuleRedo,
) -> Result<PendingCommitLogEntry>
```
Log one after-image. Same flags, but the chunk goes to `pending_redo_chunks`,
which stay needed past the commit point. Durable order
(`transaction/persist.rs:4157`): data record in the `RedoImage` data stream
(tag `0xC000_0000`, a `RedoLog` chunk), `flush_data`, `fence`, log entry with
role `RedoImage`, `flush_log`, `fence`. The home is not touched.

```rust
// transaction/state.rs:2465
pub(crate) fn publish_object_image_before_commit(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<PendingCommitLogEntry>
// transaction/state.rs:2500
pub(crate) fn write_object_home(
    &mut self, stream_id: u32, txid: u32, update: &ObjectHomeUpdate,
) -> Result<()>
```
Object images reuse the two tmemory paths with the object's packed id and
domain (`TStruct`/`TArray`). The image version comes from
`TransactionRegionRuntime::next_object_image_version()`
(`transaction/region_runtime.rs:2271`), a clock seeded above every image
version in the log. Under Redo the after-bytes are logged, otherwise the
before-bytes. `write_object_home` calls `overwrite_object_home_in_region`
(`transaction/persist.rs:2489`). It checks that the target header has the
same logical id, home version, role `TObjectPub` and length; that the block is
a live `ObjectData` chunk; and that the object header bytes are unchanged.
Then it writes only the record, flushes it and fences. `ObjectHomeUpdate`
(`transaction/object_table.rs:149`) is built by `object_home_update`
(`:2348`). It re-encodes the new values with the home's own version, so the
header, length and original log entry stay valid, and it requires the record
size to stay the same.

```rust
// transaction/state.rs:2550
pub(crate) fn publish_object_publications_before_commit_with_markers(
    &mut self, stream_id: u32, txid: u32,
    object_table: &ObjectTable, publications: &[persist::PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>>
```
Zero-style publication of objects, roots and size records (in every scheme,
new objects, roots and sizes are publications). Marks the publication
uncommitted and `records_published`, persists needed type layouts, then
(`transaction/persist.rs:4269`): append all data records, `flush_data`,
`fence`, append one `TObjectPub` log entry per record, `flush_log`. Returns a
marker per record. Under offset addressing a failure quarantines the
publication.

```rust
// transaction/state.rs:2683
pub(crate) fn publish_commit_lp(
    &mut self, stream_id: u32, txid: u32, marker: PendingCommitLogEntry,
) -> Result<()>
// :2697
pub(crate) fn publish_commit_lp_authority(&mut self, stream_id: u32, txid: u32,
    marker: PendingCommitLogEntry) -> Result<()>
// :2744
pub(crate) fn finish_commit_lp_cleanup(&mut self, stream_id: u32)
```
`publish_commit_lp` = authority, then cleanup. Offset addressing calls the two
halves separately around reference relocation (`vm/libcalls.rs:1260-1301`).

`publish_commit_lp_authority` is the commit point. It computes
`has_pending_cleanup` (non-empty `pending_linear_undo_chunks` for the stream),
sets `CommitAttempted`, and calls
`StreamPublisher::publish_commit_lp_deferred_retirement`
(`transaction/persist.rs:4429`): `mark_last_log_entry_committed` (sets bit 0
of `tx_meta` on the stream's last entry and rewrites it,
`vm/memory/tmemory/block_region.rs:5919`), `flush_log_for`, `fence_for`. On
error the sink quarantines the uncertain commit, the phase becomes
`RecoveryRequired`, and image-log retirement is blocked. On success the lease
is marked `PendingCleanup` or `Reusable`, the phase becomes
`CommitAcknowledged`, the stream leaves `uncommitted_publication_streams`, and
the LP's log block is recorded in `committed_image_log_blocks`. After
acknowledgement only infallible bookkeeping runs.

`finish_commit_lp_cleanup` is infallible. It hands the stream's undo chunks to
the runtime's claimed deferred cleanup (or keeps them in
`post_commit_linear_undo_chunks` if that fails), retries their retirement,
releases the claim so other Stores may retry, then calls
`retire_committed_image_logs` (2.5.4). Chunk retirement is best effort.

```rust
// transaction/state.rs:2522
pub(crate) fn finish_tmemory_redo_install(&mut self, stream_id: u32)
```
Redo only. Call after every home of the transaction is installed and flushed.
It moves the stream's redo chunks into `pending_linear_undo_chunks` and runs
`finish_commit_lp_cleanup`, so they retire on the undo-chunk path.

```rust
// transaction/state.rs:2121
pub(crate) fn quarantine_active_publication_for_recovery(&mut self) -> Result<()>
```
Sets `publication_recovery_required`, blocks image-log retirement, sets
`RecoveryRequired`, marks the binding, and clears the thread's current
transaction. Used for any failure whose outcome RAM rollback cannot express.

### 2.3.3 Driver order (single-version commit)

`transaction_commit_single_version_certified` (`vm/libcalls.rs:1381`):

1. Validate reads and writes. A commit with nothing durable ends without a
   publication (`:1418-1428`).
2. `durable_publication_ids()` prepares the publication (`:1433`).
3. `undo.mark_install_started()` (`:1441`); apply memory sizes.
4. `commit_staged_tmemory_records` (`:1448`, body `:7837`). Zero/Undo: log
   every undo image, then write every home with `commit_range` (write, flush,
   fence per granule; durable backend at `vm/memory/tmemory.rs:1314`). Redo:
   log every redo image; homes are returned as `RedoTMemoryInstalls`. Volatile
   memories are written directly.
5. Apply other staged records (globals, tables) in RAM.
6. Collect object work. Undo/Redo: `commit_object_payloads_into_with_homes`
   splits committed persistent objects into `home_updates` and new objects
   into publications. Zero: all become publications. Roots and tmemory sizes
   are appended as publications (`:1458-1482`).
7. `publish_object_publications_before_commit_with_markers` (`:1488`).
8. One object image per home update (`:1503-1508`). These come after the
   publications, so the last image carries the commit point.
9. Undo only: `undo.mark_irreversible_install()`, then `write_object_home` for
   every update (`:1510-1518`).
10. LP: `publish_transaction_commit_authority` (`:1529`). Test crash hooks sit
    just before and after (`:1528`, `:1541`).
11. Redo only: `install_redo_tmemory_after_commit_point` (`:1546`, body
    `:7946`): object homes first, then tmemory homes, then
    `finish_tmemory_redo_install`. A failure quarantines ("transaction committed
    durably; redo installation requires recovery").
12. `note_home_updated` per update (`:1579`).
13. `install_committed_mapped_object_publications` (Zero-style object-table
    install). A failure after the LP quarantines.
14. `complete_commit_with_persistent_root_delta` (`:1624`), then best-effort GC
    observation. `clear_active` (`transaction/state.rs:9303`) ends the
    publication and decides the lease (2.5.2).

If no image or record was logged, there is no LP, and the driver asserts that
no image was logged without a commit point (`:1569-1572`).

### 2.3.4 Durable write and fence order per scheme

Notation: D = data record append, L = log entry append, F = flush, Fe = fence,
LP = commit bit + flush + fence.

| Scheme | Prepare | Commit point | Finish |
|---|---|---|---|
| Zero, objects | all D; F(data); Fe; all L (`TObjectPub`); F(log) | LP | object-table install; nothing durable |
| Zero/Undo, tmemory | per granule: D (undo); F; Fe; L (`TMemoryUndo`); F; Fe. Then per granule: home write; F; Fe | LP | defer and retire `LinearUndo` chunks; retire older image-only log blocks |
| Undo, objects | per object: D (before-image); F; Fe; L; F; Fe. Then per object: validated home write; F; Fe | LP | as tmemory undo |
| Redo, tmemory and objects | per image: D (after-image, `RedoLog` chunk); F; Fe; L (`RedoImage`); F; Fe | LP | object homes write; F; Fe; tmemory homes write; F; Fe; then retire `RedoLog` chunks |

Flushes write back only dirty 64-byte lines per backing file
(`block_region/dirty_lines.rs`, per `docs/shisoft/2026-11-15-logging-schemes-results.md`,
"Fixes" item 2).

### 2.3.5 RAM rollback: `CommitUndo`

`CommitUndo` (`vm/libcalls/single_version_commit.rs:6`) is a RAM journal
captured before the commit (`vm/libcalls.rs:1358`). It saves the old values of
staged globals, tables, tmemory granules (`read_committed`) and volatile
objects, and notes growth.

`finish_on_error` (`single_version_commit.rs:179`) decides the outcome of a
failed commit:

| Condition | Result |
|---|---|
| Publication already requires recovery | Quarantine. |
| Commit acknowledged, or install started with growth or an irreversible install | Quarantine ("installation requires recovery"). |
| Install not started | Plain error; the transaction aborts. |
| Install started, reversible | Restore RAM (and tmemory homes by rewriting old bytes); quarantine if that fails. |

`mark_irreversible_install` (`:174`) is set by Undo before writing object
homes. The journal cannot restore homes, so a pre-LP failure after that point
quarantines the Store and recovery rolls the homes back from their undo
images. It is never a RAM-only abort.

## 2.4 Recovery entry points

### Classification

Recovery groups each stream's entries into runs with one txid. A run is
committed only if its last entry has the commit bit
(`vm/memory/tmemory/recovery.rs:2260-2300`). Undo images of uncommitted runs
become *loose* undo entries; committed ones become committed undo entries
(they set a per-granule *committed floor*). Redo images likewise
(`:2266`, `:2298`). They feed `UndoMetadata`
(`vm/memory/tmemory/recovery/undo_recovery.rs:8`) through `note_pending`,
`note_committed`, `note_redo_pending`, `note_redo_committed`
(`recovery.rs:525-536`; control activation at
`recovery/control_activation.rs:322`, `:387-389`). Object images
(`TStruct`/`TArray` domain) are kept apart from tmemory images.

### What each scheme's recovery guarantees

| Entry point | Location | Guarantee |
|---|---|---|
| Undo rollback (tmemory, Zero and Undo) | `UndoMetadata::materialize_region` / `materialize_backends`, `undo_recovery.rs:248`, `:272` | For each loose undo image above its granule's committed floor, restore the before-image. A required image whose body is missing is an error. Committed undo bodies that are still live are validated. |
| Redo replay (tmemory) | `tmemory_redo_replays`, `recovery.rs:2544`; `materialize_redo_region` / `materialize_redo_backends`, `undo_recovery.rs:164`, `:179` | For each granule, take the newest committed redo image. Replay it only if its body is still live. A retired newest body means it was already installed; an older image is never replayed over it. Two committed images with one version is an error. |
| Object home repair (Undo and Redo) | `UndoMetadata::object_home_repairs`, `undo_recovery.rs:86`; `RecoveredRegion::object_home_repairs`, `recovery.rs:1174`; `repair_object_homes`, `transaction/persist.rs:2533` | Undo: per object, write the oldest uncommitted image above the committed floor over the home. Redo: write the newest committed image if its body is live. Both kinds in one store is an error. Each repair uses the same validated overwrite as a commit. |

Home repair runs before any object body is read, on every reopen path:
file-backed store (`transaction/persist.rs:1996`), native PMEM
(`:1840`), pending recovery (`transaction/persist/pending_recovery.rs:101`)
and the test opener (`transaction/region_runtime.rs:3960`).

Reopen also:
- seeds granule versions and the object image clock above every logged undo
  or redo version (`RecoveredRegion::tmemory_version_floor`,
  `recovery.rs:1189`), so new images never fall below a committed floor;
- blocks image-log retirement if a loose undo image exists
  (`has_pending_undo_images`, `recovery.rs:1183`; `store.rs:2539`,
  `transaction/region_runtime.rs:3980`);
- notes leftover image chunks if any `LinearUndo` or `RedoLog` chunk is live
  (`has_live_image_chunks`, `vm/memory/tmemory/block_region.rs:1341`;
  `note_leftover_image_chunks`, `transaction/region_runtime.rs:2537`).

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
// transaction/state.rs:753
pub(super) struct DurableLogSegmentLease {
    runtime: TransactionRegionRuntime,
    segment: Option<region_runtime::DurableLogSegment>,
    release: DurableLogSegmentRelease,
}
// transaction/state.rs:853
enum DurableLogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
// transaction/region_runtime.rs:600
pub(super) enum LogSegmentRelease { Reusable, PendingCleanup, Uncommitted }
```

A lease starts `Reusable`. The first durable write makes it `Uncommitted`
(`mark_uncommitted`, `:868`). A durable LP makes it `PendingCleanup` if the
stream has undo chunks to clean up, else `Reusable` (`mark_commit_lp`, `:872`).
Dropping a lease releases it (`:900`).

Release kinds map to the region runtime (`release_log_segment_reusable`,
`retire_log_segment_pending_cleanup`, `retire_log_segment`,
`transaction/region_runtime.rs:3046-3059`) and then to
`StreamShard::release` (`transaction/region_runtime/log_streams.rs:150`):

| Kind | Effect on the stream name |
|---|---|
| `Reusable` | Leaves the assignment. Not a cleanup candidate. The name is never issued again. |
| `PendingCleanup` | Leaves the assignment and becomes a retired cleanup candidate, unless cleanup already finished (`reclaim_on_release`). |
| `Uncommitted` | Leaves the assignment and becomes a retired cleanup candidate. |

Fresh names come from a monotonic issuer and are never reused
(`acquire_log_segment_for_permit`, `transaction/region_runtime.rs:2592`).

### 2.5.2 `held_log_segment`: one stream per Store

`TransactionState::held_log_segment: Option<DurableLogSegmentLease>`
(`transaction/state.rs:671`) keeps a clean lease for the Store's next
transaction. The next publication takes it in `held_or_fresh_log_segment`
(`:2052`) if it belongs to the same runtime, and binds it like a fresh name.
This keeps successive transactions in one stream and one data chunk instead of
a fresh 512 KiB chunk and log block each (fix `f97a44e03f`).

`ActivePublication::release_keeping_clean_lease` (`transaction/state.rs:815`),
called from `clear_active` (`:9336`), decides:

1. Phase `CommitAttempted` or `RecoveryRequired`: mark recovery required and
   fail.
2. Phase `Prepared` or `CommitAcknowledged`, lease `Reusable`, and not
   image-only (`image_logged && !records_published`): keep the lease in
   `held_log_segment`.
3. Otherwise release it with its kind.

Suspended aborts always release (`release_log_segment_after_last_suspended_abort`,
`:1761`). Changing the shared region runtime drops a held lease
(`set_shared_region_runtime`, `:2220`). Dropping the Store drops it.

Resulting behaviour per outcome:

| Outcome | Zero | Undo | Redo |
|---|---|---|---|
| Abort before any durable effect | kept | kept | kept |
| Abort after a durable effect | released (`Uncommitted`) | same | same |
| Commit with object/root/size records only | kept | kept (new objects only) | kept |
| Commit that updates committed objects | n/a (records) → kept | released (`PendingCleanup`: undo chunks) | kept if it also published records; released if image-only |
| Commit with tmemory images | released (`PendingCleanup`) | released (`PendingCleanup`) | released if image-only; kept if records too |
| Crash, quarantine | lease ends | same | same |

Image-only commits release on purpose. Their log block can be retired only
once a *later* stream of the Store commits (2.5.4), so they must move to newer
streams.

### 2.5.3 Binding a held or fresh lease

`prepare_active_publication` calls `prepare_publication_target`, then
`target.bind`, which reaches `bind_log_segment_for_permit` /
`bind_log_segment_admitted` (`transaction/region_runtime.rs:2984`, `:2999`).
The result is a `DurableStreamBinding` (`:161`):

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
// transaction/state.rs:2785
fn retire_committed_image_logs(&mut self, stream_id: u32)
// transaction/persist.rs:1479
pub(crate) fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool>
// vm/memory/tmemory/block_region.rs:1358 (region implementation)
```

Runs at the end of `finish_commit_lp_cleanup`, in every scheme. Steps:

1. Take this stream's LP block from `committed_image_log_blocks`.
2. Stop and clear `retirable_image_logs` if there is no shared runtime, if the
   log does not support in-place homes (volatile or multi-region), or, under
   Zero and Undo, if retirement is blocked.
3. Add `(stream, block)` to `retirable_image_logs`.
4. Wait (return) if any undo chunk is pending or post-commit in this state, or
   the runtime has deferred or leftover image chunks
   (`image_chunks_outstanding`, `transaction/region_runtime.rs:2545`).
5. Wait if a control capture is in progress (`image_log_retirement_window`
   returns `None`, `:2553`).
6. Keep the newest stream. For every older one: skip it if it is below the
   seal's birth floor (persistent GC owns it), else call
   `retire_committed_image_log_block`, best effort.

The region retires the block only if (`block_region.rs:1358-1425`): it is a
live one-block `Log` chunk owned by the stream; its header has
`block_seq == 0` and no next block; its last entry has the commit bit; every
entry has a valid CRC and role `TMemoryUndo` or `RedoImage`; and no entry's
data chunk is still live at its logged generation. Object publications are
never retired here; under Zero they stay for persistent GC.

Guards, each required by `docs/shisoft/logging-retirement-model/README.md`:

| Guard | Applies to | Code |
|---|---|---|
| Keep newest committed stream (names never reissued) | all | step 6 |
| Block once an uncommitted undo image may exist | Zero, Undo | step 2; `block_image_log_retirement`, set at LP failure, quarantine, `clear_active` with uncommitted streams (`state.rs:9314`), reopen with loose undo images |
| Wait for outstanding image chunks | all (needed by Redo) | step 4 |
| Leave seal-captured streams to GC; pause during capture | Zero | steps 5-6 |

Under Redo, cleanup runs twice: at the LP (in `publish_commit_lp`) and after
install (`finish_tmemory_redo_install`). The first call consumes the LP block,
so retirement of older blocks happens at the commit point, before installs.
The current block is the newest and is kept.

### 2.5.5 TLA+ model: `tests/transaction_gc_tla/worker_stream_lease`

`WorkerStreamLease.tla` models workers that hold a lease across transactions.
Actions: `Begin`, `Effect`, `Commit(w, cleanup)`, `Abort`, `Capture`, `Crash`
(`WorkerStreamLease.tla:72-172`). `Commit(w, TRUE)` stands for every commit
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
| Retirement guards | newest, block, seal, outstanding | newest, block, outstanding | newest, outstanding |
| Lease kept after object commit | yes | only without home updates | yes unless image-only |
| Visibility | single-version, MVCC | single-version, MVCC (6a) | single-version, MVCC (6b) |
| Addressing | object table, offset | object table | object table |
| Concurrency control | all | lock-based | lock-based |
| Collector | all | all (default reference) | all (default reference) |
| GC on objects | full (copy, control capture) | whole dead chunks, then one quiescent mixed-chunk compaction | same as Undo |
| Formats | roles 0-2, kinds 0-4 | same | adds log role 3, data role 4, block kind 5, stream tag `0xC000_0000` |

## 2.7 Adding a new scheme

1. **Type, feature, alias.** Add a unit type implementing `LoggingScheme` and
   `CommitSequence`, a Cargo feature, a `SelectedLoggingScheme` alias for it,
   and extend the `compile_error!`. Decide whether the feature enables the
   reference collector.
2. **Identity.** Add a `TransactionLoggingScheme` variant; map it in the enum
   methods (`in_place_objects`, `memory_homes_after_commit`, `manifest_bits`,
   `version_store`). Set `KIND` and `NAME`.
3. **Manifest code.** Code 3 (`0x30`) is the only free value in bits 4-5. Set
   `MANIFEST_BITS`, extend `from_manifest_bits` and the round-trip test.
4. **Constants.** Choose `IN_PLACE_OBJECTS`, `HOMES_AFTER_COMMIT`,
   `ACCEPTS_REDO_RECORDS` and the `VersionStore` type, and override the derived
   ones (`IMAGE_RETIREMENT_NEEDS_FLOORS`, `CERTIFIED_COPY_ALLOWED`) if needed.
   The consumers listed in 2.2 read them; the `cfg` sites listed there do not.
5. **Restrictions.** State the scheme's facts; if a new rule combines them
   with another component, add it to `components/compatibility.rs` with its
   reason and extend `components/compatibility/tests.rs` and the golden table.
6. **Formats.** Log roles (2 bits) and data-stream tags (2 bits) are full. A
   new image kind needs a new encoding or must reuse an existing one; gate new
   codes so other builds fail closed, as `ACCEPTS_REDO_RECORDS` does.
7. **Hooks.** Implement the prepare hooks (`stage_object_payloads`,
   `publish_object_image`, `TMemoryImage`, `prepare_tmemory_image`,
   `publish_tmemory_image`) and the `CommitSequence` hooks. Keep the shared
   commit point as the single durable decision; mark irreversible pre-commit
   installs in `CommitUndo`.
8. **Recovery.** Classify the new entries in `recovery.rs:2260-2300` and
   `control_activation.rs`, add a materializer in `UndoMetadata`, and make home
   repair run on every reopen path. Seed version floors.
9. **Cleanup and retirement.** Decide how image chunks retire and which
   retirement guards apply. Re-run `docs/shisoft/logging-retirement-model/model.py`.
10. **Leases.** Check `release_keeping_clean_lease` and the cleanup rule; if
    the scheme holds a lease through pending cleanup, extend the TLA model
    first.
11. **Tests.** Add the scheme to `in_place_home_tests.rs`,
    `restart_undo_tests.rs`, the Optane crash tests and the full suite.

## 2.8 Tests and models

| Test or model | Location | Covers |
|---|---|---|
| Manifest round trip | `transaction/logging/tests.rs` | bits |
| Component rules | `transaction/components/compatibility/tests.rs`, `compatibility_golden.rs` | Zero accepts all, in-place rejections, the recorded table |
| Component matrix | `transaction/components/tests.rs:25-56` | scheme × collector |
| Manifest tag swap | `transaction/durable_gc_integration_tests/reference.rs:371-421` | stored scheme bits |
| In-place vs versioned update | `transaction/in_place_home_tests.rs:75` | home use per scheme |
| Object update under every cut | `in_place_home_tests.rs:182`, `:197` | two-field atomicity, with and without restart |
| Persistent GC around homes | `in_place_home_tests.rs:239` | homes not copied, repaired on reopen |
| Object + memory under every cut | `in_place_home_tests.rs:316` | one commit point for both |
| Tmemory restart rollback | `transaction/restart_undo_tests.rs:238-261` | version floors after restart |
| Tmemory cuts | `restart_undo_tests.rs:495`, `:500` | two-granule atomicity |
| Crash right after the LP | `restart_undo_tests.rs:508` | Redo replay |
| Cuts while retiring logs | `restart_undo_tests.rs:558` | log retirement under cuts |
| Optane crash before/after LP | `transaction/optane_home_recovery_tests.rs:112`, `:123` | real fsdax home repair and replay |
| Post-LP undo retirement failure | `transaction/persist.rs:5602` | LP success stands |
| Pre-LP failure retires the segment | `transaction/tests.rs:10082`, `:10154`, `:18103` | `Uncommitted` release |
| Same stream across transactions | `transaction/tests.rs:27075` | held lease |
| Stream allocator | `transaction/region_runtime/stream_allocator_tests.rs` | names, Known/BornUntrimmed, rebind |
| Retirement guards | `docs/shisoft/logging-retirement-model/` | placement and guards per scheme |
| Lease lifecycle | `tests/transaction_gc_tla/worker_stream_lease/` | 2.5.5 |

Crash tests use the hooks `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` and
`WASMTIME_TX_CRASH_AFTER_COMMIT_LP` (`vm/libcalls.rs:1225`, `:1244`). Recorded
results: `docs/shisoft/2026-11-15-logging-schemes-results.md`.

## 2.9 Known limits

- **One scheme per build.** A store written under one scheme cannot be opened
  by another build.
- **In-place restrictions.** Undo and Redo need object-table addressing and
  lock-based concurrency control. Both accept MVCC (Undo 6a, Redo 6b; under
  Redo a long snapshot keeps committed images out of their homes and their
  redo chunks in the log). Every collector is accepted.
- **Silent fallback.** Under Undo or Redo, volatile and multi-region logs
  publish object versions as Zero does; tmemory still follows the scheme.
- **Fixed record size.** An in-place update must keep the record length.
- **GC.** In-place stores reclaim whole dead chunks, then run one quiescent
  mixed-chunk compaction (`PagedPostmark::InPlaceCompact`) under a single
  attached Store. No control capture, so GC history is not trimmed by the
  control path.
- **Image-only commits take a fresh stream each, by design.** Their blocks
  retire once a later stream commits.
- **Undo object updates take a fresh stream each.** Pending undo-chunk cleanup
  releases the lease (`PendingCleanup`). The Kotlin app tests keep a
  4096-block log for this (commit `f97a44e03f` message).
- **Retirement switches off for the rest of the runtime** after any possible
  uncommitted undo image, and waits forever after a leftover image chunk.
  Neither flag is ever cleared in a runtime
  (`transaction/region_runtime.rs:2524`). Recovery resolves those images but
  does not retire them.
- **Tmemory on native object storage.** `CheckedModule` rejects modules with
  tmemory on native (Optane/CXL) object storage (`transaction/reopen.rs:84-88`);
  this is not scheme-specific.
- **No scheme measurements yet.** On Optane all three schemes cost about
  2.1 ms per commit, dominated by region-wide allocator work (results doc).

## 2.10 Open questions

1. **No fence before the LP on the object-publication path.**
   `publish_object_publications_before_commit_with_markers` ends with
   `flush_log` and no `fence` (`transaction/persist.rs:4413`), and
   `mark_last_log_entry_committed` does not fence before writing the bit
   (`block_region.rs:5919-5972`). The image paths do fence. The cut tests pass,
   but I did not confirm whether DAX ordering makes this safe, or whether a
   torn non-final entry would only fail recovery's CRC check
   (`recovery.rs:2254`).
2. **Redo retirement timing.** Under Redo, `retire_committed_image_logs` runs at
   the LP, before installs, and its `outstanding` check ignores
   `pending_redo_chunks`. It looks safe because the current block is the
   newest and is kept. The model orders retirement after install; confirm the
   two agree.
3. **Pending undo images on every reopen path.** `store.rs:2539` and the test
   opener block retirement when recovery finds loose undo images. The native
   PMEM path at `transaction/persist.rs:1830-1843` notes leftover chunks but I
   did not trace whether it also blocks retirement for loose images.
4. **Stale documentation.** `transaction/region_runtime/log_streams.rs:3`
   ("Every transaction leases a fresh stream") and the design doc's "Log
   retirement" paragraph predate `f97a44e03f`. The design doc lists "file-backed
   or DAX single-region logs for in-place homes" under restrictions "rejected
   at setup"; the code falls back instead (2.2).
5. **No `LoggingScheme` trait.** The design doc's §2-§4 trait
   (`LoggingScheme`, `LoggedDomain`, `HomeDomain`) does not exist; its
   Implementation section supersedes it. Confirm this is final for the manual.
6. **Lease rule for Undo may change.** The primary checkout (branch
   `research/undo-lease-hold-2026-11-18`) has uncommitted edits to the
   `worker_stream_lease` model (a `hold_pending` case) and to `state.rs`. This
   section documents `51100ce5e6` only.
7. **No direct unit test** asserts that image-only or `PendingCleanup` commits
   release the lease. Only the model and `tests.rs:27075` (lease kept) cover
   the rule.
