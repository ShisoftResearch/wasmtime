# Configurable durability logging: scheme interface and in-place object store

Date: 2026-11-14. Branch: `research/logging-schemes-2026-11-14` (from `transaction`).
Status: implemented (2026-11-15); see **Implementation** directly below, which
supersedes §2-§4 where they differ. Phase 0 results revise §2.5, §6.6, §6.7
and §10 ([Phase 0 results](2026-11-14-logging-phase0-results.md)).

## Implementation (2026-11-15)

Two decisions changed the design after review:

1. **One primary scheme, set by object storage; linear memory follows it.**
   It is a build component (`TransactionLoggingScheme`, features
   `transaction-logging-undo` / `transaction-logging-redo`, neither = Zero),
   validated with the other components and recorded in bits 4-5 of the checked
   manifest's recovery-format byte (Zero = 0, so existing manifests and new
   Zero manifests are unchanged).

   | Primary | Objects | Linear memory |
   |---|---|---|
   | Zero (default) | out-of-place versions (data as log) | undo, in place (as before) |
   | Undo | in-place homes, before-images | undo, in place |
   | Redo | in-place homes, after-images | redo, installed after the commit point |

   A transaction therefore never mixes commit mechanisms, and no cross-scheme
   decision record is needed. Roots, globals and memory sizes stay publications
   in every scheme; their adoption follows the same commit point.
2. **Each scheme owns its commit sequence.** The shared steps are prepare
   (before the commit point), the commit point, and finish (after it):

   | Scheme | Prepare | Commit point | Finish |
   |---|---|---|---|
   | Zero | data records durable, then one log entry each | commit bit on the last entry | object-table install |
   | Undo | before-images durable, then homes written in place and flushed | commit bit on the last image entry | retire the undo chunks |
   | Redo | after-images durable | commit bit on the last image entry | install homes and flush, then retire the redo chunks |

   All three use the stream's existing durable commit primitive (the bit on the
   transaction's last entry) as the point itself; what differs is what precedes
   and follows it, and what recovery does.

**Formats.** Log role `RedoImage` = 3 (the free 2-bit code), data-record role 4,
block kind `RedoLog` = 5, data stream tag `0xC000_0000`. Object images reuse
the image records with the object's packed id and domain (TStruct/TArray);
undo images of both domains live in `LinearUndo` chunks. Default stores never
contain any of these.

**In-place homes.** An object's first committed record is its home. Later
commits of that object re-encode the values with the home's own version, so
the header, length and original log entry stay valid; only values change
(`ObjectTable::object_home_update`). The write is
`DurableRegionStorage::overwrite_object_home`, which checks the target's
header identity, block kind and object header before writing, flushing and
fencing. Volatile or multi-region logs fall back to Zero-style publication.
Object image versions come from a runtime clock seeded above every image
version in the log. After a pre-commit-point failure that already wrote homes,
the store is quarantined (recovery rolls back) rather than RAM-aborted.

**Recovery.** Images are routed by the domain in their log entry. Linear
memory: undo rollbacks as before; Redo replays the newest committed image per
granule if its body is present (a retired newest body was installed). Objects:
the same rules produce home repairs, applied on every reopen path (file-backed,
native PMEM, pending recovery, test) before any object body is read, through
the same validated overwrite (`TxDurableLog::repair_object_homes`).

**Log retirement.** Every transaction gets a fresh stream and so a fresh
512 KiB log block. Persistent GC reclaims them only through control capture,
which in-place stores do not have; without a rule of their own their log only
grew (about 4,000 commits fill a 2 GiB region). Every scheme now retires a
committed transaction's log block at commit
(`TransactionState::retire_committed_image_logs`,
`retire_committed_image_log_block`). A block qualifies only if it is the
stream's single log block, every entry is an undo or redo image, the last entry
carries the commit bit, and no entry's data chunk is still live at its logged
generation; the region checks all of this itself. Object publications under
Zero are the objects themselves and stay for GC.

Where and under which guards was decided by model checking
([logging-retirement-model](logging-retirement-model/README.md)): commit-time
and GC-time retirement are equally correct with the same guards, and
commit-time is cheaper because a reused block's pages are already mapped (a
fresh block costs a first-touch page fault of about 4 µs). The guards, each
shown necessary by a counterexample when removed:

- *Stream names* (every scheme). Reopen derives the stream issuer's floor from
  the streams still in the log, and a name must never be issued twice. Each
  transaction state keeps its newest committed block.
- *Floors* (Zero, Undo). Recovery skips an uncommitted undo image at or below
  the committed floor of its granule; that is what keeps a rollback left by an
  old failed commit from undoing a later committed write. Retirement stops for
  the runtime once an uncommitted undo image may exist: recovery finds one, a
  commit marker fails, a publication is quarantined, or a transaction ends with
  durable uncommitted entries. In-flight writers are no hazard under lock-based
  concurrency control: a writer owns its granules until it finishes.
- *Outstanding chunks* (Redo; applied to every scheme). Redo recovery takes
  the newest committed image of a granule. If an older image's chunk
  retirement failed and a newer image's log block is retired, recovery would
  replay the older one. Retirement waits while a chunk retirement is deferred,
  and stops for the runtime when reopen finds a live image chunk.
- *Seals* (Zero). A selected control seal validates the streams it captured
  on reopen, so retirement leaves streams below the seal's birth floor to
  persistent GC, and pauses while a capture is in progress.

Limitation: after a crash that leaves an uncommitted undo image or a live
image chunk, retirement stays off for that storage, because recovery resolves
them on every reopen but does not retire them yet. The model shows that
retiring resolved pending images at recovery is correct (`commit+resolve`).

**GC.** In-place stores reclaim whole dead chunks only: the mixed-chunk
cleaner and control capture (which copy survivors and certify their bytes) are
skipped. Fragmentation is therefore a result to report, and GC history is not
trimmed by the control path (a space cost).

**Restrictions** (rejected at setup): single-version visibility, object-table
addressing, lock-based concurrency control, reference collector, file-backed
or DAX single-region logs for in-place homes.

**Verification** (persistence simulator, every flush and fence cut, with and
without restart): linear memory two-granule atomicity, object two-field
atomicity, object + memory in one transaction, crash right after the commit
point (Redo replay), GC around in-place updates; all in Zero, Undo and Redo.

All paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/`, `experiments/`, `scripts/` or `docs/`. Line numbers are for commit
`96a1ab92dd`. Everything cited was read directly; nothing was run. Statements
marked **(unverified)** are inferences that Phase 0 must confirm.

## 0. Summary

The thesis proposal promises "Configurable logging strategies ranging from
log-less approaches to full write-ahead logging"
(`/home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:57`). The runtime
today has two hard-coded durability paths:

- **Zero** for objects, roots and size records: an out-of-place publication
  that is its own home.
- **Undo** for transactional linear memory: before-image, then in-place write.

This design does four things:

1. Names those two paths as instances of one small interface, with no change in
   behaviour or on-media bytes.
2. Adds **Redo** for tmemory.
3. Adds an **in-place object layout** ("home records") that runs beside the
   existing versioned layout and supports Undo and Redo for objects.
4. Binds the chosen scheme per data domain into the store, so a store cannot be
   reopened under a different scheme.

Main decisions:

| Decision | Choice |
|---|---|
| Shape of the interface | Two orthogonal traits. `LoggingScheme` is the protocol (4 constants, 2 functions). `LoggedDomain` / `HomeDomain` is home access. Install and retirement belong to the commit driver, not the scheme. |
| Commit marker | Unchanged: the low `tx_meta` bit on the last log entry of the transaction's run, whatever its role. Mixed schemes share it by construction. |
| Log entry role | The 2-bit field stops naming a domain and names the image kind: `Publication`, `BeforeImage`, `Gc`, `AfterImage`. The domain is already in the top 4 bits of `logical_id`. The one free code is enough. |
| Selection | Setup-time `LoggingProfile` in `TransactionComponentConfig`. Cargo features gate availability, as collectors do. Defaults unchanged. |
| In-place home | The object's first-promotion publication record, in a new `ObjectHome` block kind. Headers are immutable; only the value slots are overwritten. The home is found through the existing committed-winner path, so no new durable index is needed. |
| Object images | Slot-range images addressed by object id and slot index, not by byte address. References inside images are stable object ids, so they need no fix-up. |
| GC in v1 | Reference collector only, never overlapping a transaction. The change log is empty when a cycle starts. |
| Format binding | Profile code in the high nibble of the manifest's recovery-format byte, plus a region metadata descriptor. A default store stays byte-identical. |

Two findings affect the evaluation and should be settled first (§8):

- Data and log flushes cover a whole 512 KiB chunk or block, not the bytes
  written. On Optane this is likely to hide the differences between schemes.
- Checked native (Optane/CXL) storage rejects modules that contain tmemory, and
  the benchmark harness has no DAX backend. The tmemory Undo-vs-Redo comparison
  therefore has no Optane path today.

## 1. Current state

### 1.1 Durable primitives

- **Log entry.** `TxLogEntry` is 32 bytes: `logical_id`, `version`, `tx_meta`,
  data block and offset, CRC, `entry_meta` (`vm/memory/tmemory/durable_log.rs:396-404`).
  `entry_meta` packs a 2-bit role and a 30-bit data-block generation (`:416-450`).
  Roles are `TObjectPub=0`, `TMemoryUndo=1`, `Gc=2`; code 3 is rejected (`:453-470`).
- **Data record.** `TxDataRecordHeader` is 24 bytes: `logical_id`, `version`,
  `kind`, `role`, `payload_len`, `type_info` (`durable_log.rs:695-702`). Its
  `role` is a `u16`; values 0-2 mirror the log roles and 3 is `OffsetVersion`
  under `transaction-address-offset` (`:705-711`, `:752-760`).
- **Domain.** The top 4 bits of `logical_id` are a `PackedGranuleDomain`:
  `TMemory`, `TMemorySize`, `TGlobal`, `TTable`, `TTableSize`, `TStruct`,
  `TArray` (`durable_log.rs:554-562`).
- **Block kind.** `Free`, `Log`, `ObjectData`, `LinearUndo`, `Metadata`
  (`durable_log.rs:42-48`). Unknown kinds are an error (`:51-60`). The kind of a
  data chunk is derived from the record role (`block_region.rs:3785-3797`).
- **Data streams.** `DurableDataStream { ObjectPublication, TMemoryUndo }`
  (`transaction/persist.rs:525-529`) selects a tagged stream id, `0x4000_0000`
  or `0x8000_0000` over a 30-bit transaction stream id (`:531-546`). Each
  tagged stream has one chunk tail; a kind change allocates a new chunk
  (`block_region.rs:4379-4396`).
- **Commit marker.** There is no separate commit record. The marker sets bit 0
  of `tx_meta` on the stream's last log entry and rewrites that entry
  (`block_region.rs:4531-4586`). Recovery treats a contiguous run of entries
  with one txid as a transaction, committed only if its last entry has the bit
  (`recovery.rs:2216-2224`, `:2230`, `:2483-2487`).
- **Flush unit.** `flush_data_chunk` flushes `chunk_blocks * BLOCK_SIZE` and
  `flush_log_block` flushes a whole block (`block_region.rs:4587-4599`,
  `:6075-6087`). On DAX that is a CLWB loop over the range (`:2701-2712`).

### 1.2 Zero path (objects, roots, size records)

`StreamPublisher::publish_object_publications_before_commit_with_markers`
(`persist.rs:3751-3898`):

1. Append every body to the `ObjectPublication` stream (`:3848-3858`). The
   direct-offset build takes a separate branch that reserves destinations and
   serialises a graph (`:3761-3845`).
2. `flush_data`, `fence` (`:3860-3861`).
3. Append one provisional log entry per body, role `TObjectPub` (`:3864-3892`).
4. `flush_log`, with no fence (`:3894`).

The marker follows: mark, `flush_log_for`, `fence_for`
(`persist.rs:3911-3930`). After it, the object table is updated in memory
(`libcalls.rs:1470-1490`). Nothing is retired at commit; superseded versions
are left to GC. Roots and tmemory size records are built as
`PendingPublication`s and go through the same call (`persist.rs:548-600`,
`libcalls.rs:1425-1432`). GC compaction also publishes its copies this way
(`state.rs:8113-8126`).

### 1.3 Undo path (tmemory)

`StreamPublisher::publish_tmemory_undo_before_in_place_write`
(`persist.rs:3639-3684`), once per 64-byte granule:

1. Append the before-image to the `TMemoryUndo` stream.
2. `flush_data`, `fence`.
3. Append a log entry, role `TMemoryUndo`.
4. `flush_log`, `fence`.

The before-image is read from the home and stamped with version `current + 1`
(`tmemory.rs:377-401`). After all undo records are durable, each granule is
written in place, flushed and fenced (`tmemory.rs:1188-1196` for file-backed,
`:1525-1538` for DAX), and its in-memory version is bumped (`:351-375`). That
is three fences per granule before the marker's own fence.

At the marker the undo chunk is retired, best effort
(`persist.rs:3900-3909`). The runtime path defers and retries instead
(`state.rs:2545-2565`, `:8977-9050`). Retirement is by chunk and generation
(`LinearUndoChunkId`, `persist.rs:265-269`, `:3360-3370`).

There are four callers of this path:

| Caller | Location |
|---|---|
| Single-version commit | `libcalls.rs:7646-7722` |
| Owned-memory commit | `state.rs:4739-4783` |
| MVCC commit | `libcalls.rs:2382-2395` |
| Benchmark MVCC installer | `state.rs:9797-9850` |

### 1.4 Commit orchestration

`transaction_commit_single_version_certified` (`libcalls.rs:1341-1532`):

1. Apply memory-size records (`:1403-1407`).
2. `commit_staged_tmemory_records`: undo log, then in-place writes (`:1408-1409`).
3. Apply the other staged records (`:1411-1415`).
4. Build object, root and size publications (`:1417-1433`) and publish them (`:1434-1447`).
5. Choose the marker: the last publication marker, else the last undo marker (`:1446`).
6. Publish the marker (`:1448-1468`, `:1221-1261`).
7. Install objects in the table; a failure here quarantines the store for recovery (`:1470-1508`).

An in-memory `CommitUndo` captured before the commit handles in-process
failure before the marker (`libcalls.rs:1319`). `StreamPublisher::abort_transaction`
is a no-op (`persist.rs:3932-3935`).

### 1.5 Recovery

`replay_stream` (`recovery.rs:2167-2347`) classifies each entry:

- Committed `TObjectPub` becomes a winner candidate (`:2289-2313`).
- Committed `TMemoryUndo` is recorded as a committed version floor (`:2246-2249`).
- `TMemoryUndo` in a run with no marker is a loose undo (`:2216-2224`, `:2337-2343`).

Loose undos are joined against committed floors from every stream and region.
A loose undo is needed only if its version is above the floor for that granule
(`recovery/undo_recovery.rs:35-39`). A needed undo whose body is missing is a
fatal error (`:97-106`); a committed undo whose body was retired is fine
(`:111-121`). Rollback takes the oldest version per granule and writes the home
(`tmemory.rs:489-530`, `:123-178`).

Object winners are validated against both headers: the data header and the
inner `TxObjectHeader` must carry the winner's version (`recovery.rs:1362-1400`).

### 1.6 Object model

- Staging is per whole object: `StagedObjectRecord` holds a full `ObjectPayload`
  (`transaction/state.rs:1281-1283`, `:5060-5090`).
- At commit, each staged object that is persistent or being promoted becomes a
  whole-record `PendingPublication` (`state.rs:8324-8402`; the fork is at
  `:8367-8393`).
- A record is `TxObjectHeader` (28 bytes), an optional array length, then
  20-byte value slots (`transaction/object_heap.rs:34`, `:134-141`, `:1586-1610`).
  A struct's size is fixed by its type and an array's by its length, so every
  object has a fixed record size for life.
- A reference in a slot is `object_index + 1`, with 0 for null
  (`transaction/object_value.rs:53-93`). It is an identity, not an address.
- The object table slot holds a `TxRecordHandle`; a persistent record is a
  mapped source plus offset (`object_table.rs:49-63`, `object_heap.rs:207-221`).
  The table is rebuilt from the log on recovery (`config.rs:337-340`).
- Reclamation is by whole chunk (`block_region.rs:3445`), with moving compaction
  to empty chunks. There is no reuse of space inside a live chunk.
- GC copy certificates carry a CRC32 of the raw object bytes
  (`persist/gc_copy.rs:55`, `:393-397`).

### 1.7 Configuration

- `DurabilityPolicy` has one variant, `VolatileRollbackOnly`, stored in
  `TransactionConfig` and never consulted (`config.rs:319-321`, `:343`, `:358`).
- `ConcurrencyControl::ensure_compiled_for_build` rejects a policy the build
  does not contain (`config.rs:305-312`).
- `TransactionBuildComponents` validates visibility and addressing against the
  build (`components.rs:31-74`). `TransactionComponentConfig::validate` checks
  the backend and collector (`:196-215`).
- Collectors use features for availability and setup for choice
  (`collector.rs:35-52`). The collector tag is written to the manifest and
  checked on reopen (`collector.rs:56-66`, `reopen.rs:186-187`, `:229-235`).
- Checked storage accepts tmemory only on the file backend
  (`reopen.rs:68-72`), and the file backend "does not establish persistence for
  transactional linear memory" (`components.rs:97-99`).

## 2. The interface

### 2.1 Critique of the prior sketch

The sketch was `log / install(phase) / recover / retire` on one trait. Its
table of what each scheme logs, when it writes the home and what recovery does
is correct. I disagree with the trait in six places:

1. **`log` should not return "the marker".** The marker is whichever entry is
   last in the run. A scheme returns receipts; the driver picks the last one.
2. **`install(change, phase)` is not scheme behaviour.** Each scheme has one
   fixed phase, so the phase is a constant. The act of writing a home differs
   by domain (granule, object slots), not by scheme. Putting it on the scheme
   forces either 3 x N implementations or schemes that reach into domain
   internals.
3. **A per-record `recover` is not enough.** Undo needs the cross-stream floor
   join and oldest-version selection (§1.5). Redo needs newest-version
   selection. The scheme should only classify; a shared reducer resolves.
4. **Missing-body semantics are asymmetric and must be explicit.** A needed
   before-image that is missing is fatal. A committed after-image that is
   missing means "already installed and retired". The sketch has nowhere to say
   this.
5. **`retire(sink, markers)` has the wrong unit and owner.** Retirement is per
   data chunk and generation, is best effort, and is already deferred and
   retried by the state (§1.3). The scheme should only say when a chunk
   becomes retirable.
6. **There is no abort.** An Undo scheme that has written homes before the
   marker must restore them when a later step fails in-process. Today that is
   an ad hoc `CommitUndo`.

One correction to the table: Zero is not "no install". It has a volatile
install after the marker (the object table). That step is common to every
scheme and belongs to the driver.

### 2.2 Traits

```rust
// transaction/logging/mod.rs (new)

/// Durable scheme tag. Also the profile code stored in the manifest.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoggingSchemeKind { Zero = 0, Undo = 1, Redo = 2 }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitPhase { BeforeMarker, AfterMarker }

/// When the log bodies written for a transaction stop being needed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetireWhen {
    /// Never by the commit path; GC reclaims superseded versions. (Zero)
    Superseded,
    /// Once the marker is durable. (Undo)
    AtMarker,
    /// Once the home writes are flushed and fenced. (Redo)
    AfterHomeFlush,
}

/// Whether the body a log entry points to is still readable:
/// block active or sealed, expected kind, matching generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BodyState { Present, Retired }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecoveryAction {
    /// The record is the committed state. (Zero, committed)
    Adopt,
    /// Write the before-image back to the home. (Undo, uncommitted)
    Restore,
    /// Write the after-image to the home. (Redo, committed, body present)
    Replay,
    /// Nothing to do.
    Discard,
}

/// What a scheme made durable before the marker.
pub(crate) struct Logged {
    /// One per change, in append order. The driver uses the last as marker.
    pub(crate) entries: Vec<PendingCommitLogEntry>,
    /// Chunks holding this scheme's bodies; retired per `RETIRE`.
    pub(crate) chunks: BTreeSet<LogChunkId>, // today's LinearUndoChunkId
}

/// The protocol. Three implementations: `Zero`, `Undo`, `Redo`.
pub(crate) trait LoggingScheme<D: LoggedDomain> {
    const KIND: LoggingSchemeKind;
    /// Log entry role written by `log`.
    const ROLE: TxLogEntryRole;
    /// When the driver calls `HomeDomain::write_home`; `None` for Zero.
    const HOME_WRITE: Option<CommitPhase>;
    const RETIRE: RetireWhen;

    /// Make this scheme's records for `changes` durable enough that the
    /// driver may proceed to `HOME_WRITE` or to the marker.
    fn log<S: DurableSink>(
        publisher: &mut StreamPublisher<'_, S>,
        domain: &D,
        changes: &[D::Change],
    ) -> Result<Logged>;

    /// Pure classification of one recovered log entry of role `ROLE`.
    /// An error means the store cannot be recovered safely.
    fn recover(committed: bool, body: BodyState) -> Result<RecoveryAction>;
}

/// A data domain that can describe a change as bytes.
pub(crate) trait LoggedDomain {
    type Change;
    /// logical_id, version, kind, type_info for the data record header.
    fn record_header(&self, change: &Self::Change) -> Result<ImageHeader>;
    /// Zero: the whole new record. Redo: the after-image.
    fn new_image(&self, change: &Self::Change, out: &mut Vec<u8>) -> Result<()>;
}

/// A domain with a mutable home. Required by Undo and Redo.
pub(crate) trait HomeDomain: LoggedDomain {
    /// Read the current home bytes that `change` will overwrite.
    fn before_image(&self, change: &Self::Change, out: &mut Vec<u8>) -> Result<()>;
    /// Overwrite the home. No flush.
    fn write_home(&mut self, change: &Self::Change) -> Result<HomeExtent>;
    /// Flush every extent, then one fence.
    fn persist_homes(&mut self, extents: &[HomeExtent]) -> Result<()>;
    /// Recovery: apply a recovered image (Restore or Replay). No flush.
    fn apply_image(&mut self, header: ImageHeader, image: &[u8]) -> Result<HomeExtent>;
}
```

The implementations are `impl<D: LoggedDomain> LoggingScheme<D> for Zero` and
`impl<D: HomeDomain> LoggingScheme<D> for Undo` (likewise `Redo`). A pairing
that makes no sense, such as Undo for root records, does not type-check. That
is the build-time rejection for scheme-domain pairs.

The scheme table, now as constants:

| | `ROLE` | `HOME_WRITE` | `RETIRE` | `recover(committed, body)` |
|---|---|---|---|---|
| Zero | `Publication` | `None` | `Superseded` | committed: `Adopt`. Uncommitted: `Discard`. |
| Undo | `BeforeImage` | `BeforeMarker` | `AtMarker` | committed: `Discard`. Uncommitted and present: `Restore`. Uncommitted and retired: error, unless the reducer finds it covered by a committed floor. |
| Redo | `AfterImage` | `AfterMarker` | `AfterHomeFlush` | committed and present: `Replay`. Committed and retired: `Discard`. Uncommitted: `Discard`. |

### 2.3 Commit driver

The driver is straight-line code in the commit functions, not a trait object.
It replaces the direct `StreamPublisher` calls in the four tmemory callers
(§1.3) and the publication call at `libcalls.rs:1434-1447`.

```rust
pub(crate) struct CommitLog {
    last_entry: Option<PendingCommitLogEntry>,
    retire_at_marker: BTreeSet<LogChunkId>,
    retire_after_install: BTreeSet<LogChunkId>,
}

impl CommitLog {
    /// Phases P1/P2. Calls `Sch::log`. If `HOME_WRITE == BeforeMarker`,
    /// then calls `write_home` for each change and `persist_homes` once.
    fn stage<Sch, D, S>(&mut self, publisher, domain: &mut D, changes: &[D::Change]) -> Result<()>;
    /// Phase P3. Marks `last_entry`, flushes, fences.
    fn publish_marker<S>(&mut self, publisher) -> Result<()>;
    /// Phase P4, for schemes with `HOME_WRITE == AfterMarker`.
    fn install<Sch, D>(&mut self, domain: &mut D, changes: &[D::Change]) -> Result<()>;
    /// Phase P5. Hands chunk sets to the existing deferred-retirement queues.
    fn retirable(&mut self) -> RetirableChunks;
}
```

In-process abort before the marker needs no new durable action. The caller
already holds the staged values and, for Undo domains, restores the homes from
the before-images it just read. This replaces the tmemory part of `CommitUndo`
and gives object homes the same treatment. The records left in the log have no
marker, so recovery restores (Undo) or discards (Zero, Redo) them; restoring an
already-restored home is idempotent.

### 2.4 Today's paths as instances, with no behaviour change

| Today | Becomes | Body of `log` |
|---|---|---|
| `publish_object_publications_before_commit_with_markers` (`persist.rs:3751-3898`) | `Zero::log` over the `Objects`, `Roots` and `Sizes` domains | Moved verbatim, including the direct-offset branch, which stays private to the versioned-object domain |
| `publish_tmemory_undo_before_in_place_write` (`persist.rs:3639-3684`), called per granule | `Undo::log` over the `TMemory` domain | Loops over the changes and performs the same per-granule sequence |
| `prepare_tmemory_undo_record` (`tmemory.rs:377-401`) | `TMemory::before_image` and `record_header` | Same read and version stamp |
| `commit_staged_tmemory_granules_direct` (`tmemory.rs:419-427`) | `TMemory::write_home` and `persist_homes` | Phase 1 keeps the per-granule flush and fence inside `write_home`; `persist_homes` is empty |
| Marker choice at `libcalls.rs:1446` | `CommitLog::last_entry` | Same rule: last entry appended |
| `publish_commit_lp` retiring when the marker's role is `TMemoryUndo` (`persist.rs:3900-3909`) | `RETIRE == AtMarker` chunk set | Same chunks; they are already tracked per stream (`state.rs:2335-2338`) |

Roots and size records implement only `LoggedDomain`, so only Zero applies to
them. The proof that Phase 1 changes nothing is the existing event-order
tests: the recording backend logs every append, flush, fence, mark and
retirement (`persist.rs:3938-3950`), and those sequences must be identical
before and after.

### 2.5 Roles, streams and block kinds

The role field has one free code and three new record types are wanted
(tmemory redo, object undo, object redo). The field does not need to name the
domain, because `logical_id` already does (§1.1). So the role names the image
kind:

| Code | `TxLogEntryRole` | Was | Change |
|---|---|---|---|
| 0 | `Publication` | `TObjectPub` | Rename only |
| 1 | `BeforeImage` | `TMemoryUndo` | Rename; now valid for object domains too |
| 2 | `Gc` | `Gc` | None |
| 3 | `AfterImage` | rejected | New |

| Code | `TxDataRecordRole` | Change |
|---|---|---|
| 0, 2, 3 | `TObjectPub`, `Gc`, `OffsetVersion` | None |
| 1 | `BeforeImage` | Rename of `TMemoryUndo`; the domain is `header.kind`, which the undo path already sets and checks (`recovery.rs:2456-2459`) |
| 4 | `AfterImage` | New |
| 5 | `ObjectHome` | New: a home record (§5) |

| Code | `BlockKind` | Change |
|---|---|---|
| 3 | `LinearUndo` | Holds before-images of any domain; rename to `UndoLog` |
| 5 | `RedoLog` | New. Separate from undo because the retirement rule differs and a chunk is retired whole |
| 6 | `ObjectHome` | New. Marks bodies that are mutable in place |

| Tag | `DurableDataStream` | Change |
|---|---|---|
| `0x4000_0000` | `ObjectPublication` | None |
| `0x8000_0000` | `BeforeImage` | Rename of `TMemoryUndo` |
| `0xC000_0000` | `AfterImage` | New: the one free value of the 2-bit tag |
| (none) | `ObjectHome` | New: shares the `ObjectPublication` tag, with its own tail per block kind |

**Revised after Phase 0** ([results](2026-11-14-logging-phase0-results.md) §8).
The first draft gave `ObjectHome` a third tag bit and assumed transaction
stream ids stay at or below `0x1fff_ffff`. They do not: application streams are
issued from `0x2000_0000` to `0x3fff_ffff` (`region_runtime.rs:68-70`,
`:122-134`), so a third tag bit would collide with existing tagged ids. The
2-bit tag has exactly one free value, used for after-images. Object homes stay
on the `ObjectPublication` tag; the data-stream cursor is keyed by (tag, block
kind) so `ObjectHome` chunks keep a tail separate from immutable publication
chunks. Phase 1 must confirm that chunk-tail recovery reconstructs cursors by
block kind, or persist the kind next to the tag.

Default stores write none of the new codes, so their bytes do not change. A
binary without this work fails closed on a store that uses them, because it
rejects unknown roles and kinds (§1.1).

## 3. Durable ordering

"Flush" means the data reaches the device queue; "fence" means it is ordered
before later stores. Each numbered step is durable before the next begins
unless stated.

### 3.1 Zero (unchanged)

1. Append all bodies; flush data; fence.
2. Append all provisional log entries; flush log.
3. Marker on the last entry; flush log; fence.
4. Volatile install (object table).
5. No retirement. GC reclaims superseded versions later.

### 3.2 Undo (unchanged for tmemory in Phase 1)

1. For each change: append the before-image; flush data; fence; append the log
   entry; flush log; fence.
2. For each change: write the home; flush; fence.
3. Marker; flush log; fence.
4. Volatile install.
5. Retire the undo chunks, best effort, any time after step 3.

The invariant is: a home is overwritten only after its before-image and the
log entry that points to it are both durable.

A batched form is a later option (Phase 6): all before-images, one data flush
and fence, all entries, one log flush and fence, all home writes, one fence.
It gives the same guarantees with four fences per transaction instead of
`3n + 1`. It must be measured as its own configuration.

### 3.3 Redo (new)

1. Append all after-images; flush data; fence.
2. Append all log entries, role `AfterImage`; flush log.
3. Marker; flush log; fence. The transaction is now durable.
4. Write every home; flush each; one fence.
5. Volatile install.
6. Retire the redo chunks, any time after step 4's fence.

The invariant is: a home is overwritten only after the marker is durable, and
a redo body is retired only after the home that it describes is durable.

In v1 step 4 is synchronous and happens while the transaction still owns its
write set, so no reader sees a home that lags the log. Two fences sit on the
path to durability (steps 1 and 3) against four for batched Undo. Step 4 is
the part that a later deferred-install variant would move off the commit path.

### 3.4 Mixed schemes in one transaction

A transaction may touch several domains with different schemes: for example
tmemory under Redo, objects under Undo, and roots under Zero. All of its
entries go to one stream under one txid, so they form one run and one marker
commits all of them. The canonical order is:

| Phase | Action | Schemes involved |
|---|---|---|
| P0 | Validate, reserve versions, reserve tmemory capacity, apply memory-size growth. Fallible; nothing durable. | all |
| P1 | Log before-images (durable), then write and fence those homes. | Undo |
| P2 | Append bodies and after-images; flush data; fence; append entries; flush log. | Zero, Redo |
| P3 | Marker on the last entry appended in P1 or P2; flush; fence. | all |
| P4 | Write and fence homes. | Redo |
| P4' | Volatile installs; complete the commit. | all |
| P5 | Retire undo chunks (after P3) and redo chunks (after P4). | Undo, Redo |

This is today's order with Redo added. Undo first (P1) matches
`libcalls.rs:1408` preceding `:1434`. If the transaction has only Undo
changes, the marker is the last undo entry, as today.

Failure handling:

- **Before P3, in process.** Restore the Undo homes from the in-memory
  before-images; release the transaction. Log records without a marker are
  harmless (§2.3).
- **P3 returns an error.** The marker may or may not be durable. The existing
  quarantine applies unchanged (`persist.rs:3924-3928`, `state.rs:2532-2538`).
- **After P3.** The transaction is committed. A failure in P4 or P4' is
  handled like today's post-marker object-install failure: quarantine and
  recover (`libcalls.rs:1493-1508`). Recovery replays the after-images.

## 4. Selecting a scheme

### 4.1 Domains and profile

```rust
/// Persistent object storage layout. Fixed for the life of a store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionObjectLayout {
    /// Every committed write appends a new version. Zero logging. (default)
    Versioned,
    /// One home record per object, overwritten under Undo or Redo.
    InPlace(InPlaceLogging),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InPlaceLogging { Undo, Redo }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TMemoryLogging { Undo, Redo }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionLoggingProfile {
    pub tmemory: TMemoryLogging,          // default Undo
    pub objects: TransactionObjectLayout, // default Versioned
    // Roots and size records are always Zero; there is no field.
}
```

`TransactionComponentConfig` gains `logging: TransactionLoggingProfile`,
defaulting to `{ Undo, Versioned }`. The legacy `TransactionConfig` replaces
its unused `DurabilityPolicy` (`config.rs:319-321`) with the same profile, so
the tmemory DAX path and the benchmark harness can select a scheme.

I recommend setup-time selection with feature-gated availability, not one
feature per scheme. One binary can then run every scheme in a benchmark
matrix, which removes build differences from the comparison. The dispatch is
one `match` per commit, which is negligible beside a fence. This is how
collectors already work (§1.7). It differs from concurrency control, which is
compile-time because it changes generated barriers; logging does not.

### 4.2 Cargo features

| Feature | Enables | Default |
|---|---|---|
| `transaction-logging-redo` | `Redo`, `AfterImage` records, redo recovery | off |
| `transaction-logging-inplace-objects` | `InPlace` layout, `ObjectHome` records, object images | off |

With both off, the new code is not compiled and the build is today's build.
A profile that names an unavailable scheme is rejected by
`ensure_compiled_for_build`-style checks, as `ConcurrencyControl` does
(`config.rs:305-312`).

### 4.3 Validation matrix

Build time, as `compile_error!` in `transaction/logging/mod.rs`:

| Combination | Result |
|---|---|
| `transaction-logging-inplace-objects` with `transaction-mvcc` | Rejected. v1 is single-version. |
| `transaction-logging-inplace-objects` with `transaction-address-offset` | Rejected. v1 is object-table addressing. |
| `transaction-logging-inplace-objects` without `transaction-gc-reference` | Rejected. No admissible collector would exist. |

Setup time, in `TransactionComponentConfig::validate` (`components.rs:196-215`)
and the legacy config setters:

| Requested | Check | Result |
|---|---|---|
| Any scheme not compiled | availability | "logging scheme X is not compiled into this build" |
| `InPlace` with a collector other than `Reference` | `persistent_collector` | Rejected. `Reference` is synchronous and exposes no partial cycle (`collector.rs:74-77`, `:86-88`). |
| `InPlace` with `interleave_transactions` | `validate_gc` (`collector.rs:68-82`) | Rejected. |
| `InPlace` with optimistic or timestamp concurrency control | `build.concurrency_control` | Rejected in v1; see §9 item 6. |
| `InPlace` on volatile storage | `storage` | Rejected. Nothing to log. |
| `tmemory: Redo` with the VMemory backend | backend | Rejected. No durable home. |
| `tmemory: Redo` under MVCC | visibility | Rejected in v1; the MVCC installer is a separate path (`libcalls.rs:2382-2395`). |
| Open with a profile that differs from the stored one | manifest and region (§5.8) | "logging profile mismatch: storage uses X, selected Y" |

## 5. Redo for tmemory

### 5.1 Record

The after-image record is the before-image record with a different role and
the new bytes:

- Data header: `logical_id` is the packed granule id; `version` is the
  granule's version after this write (`current + 1`, as undo stamps today);
  `kind = TMemory`; `role = AfterImage`; `payload_len = 64` (shorter for the
  last granule); `type_info = 0`.
- Payload: the full new granule.
- Stream `AfterImage`, block kind `RedoLog`, log role `AfterImage`.

Whole-granule images are physical and idempotent. A granule is one cache line,
so there is nothing to gain from a finer delta.

### 5.2 Commit path

`commit_staged_tmemory_records` (`libcalls.rs:7646-7722`) becomes:

1. Collect participants and staged granules (unchanged).
2. `stage::<Redo, TMemory, _>`: after-images and entries, no home writes.
3. Return the staged set to the caller instead of writing it.
4. After the marker: `install::<Redo, TMemory>` writes all granules, flushes
   each, fences once, then bumps versions and clears the staged set.

Memory growth stays in P0: the grow at `libcalls.rs:1403-1407` already precedes
the tmemory step, and the committed size is published as a Zero record. The
other three callers (§1.3) get the same split; the owned-memory path
(`state.rs:4739-4783`) is the simplest and should move first.

### 5.3 Recovery

For each tmemory logical id, take every committed `AfterImage` entry whose
body is `Present`:

1. Apply the committed tmemory size first, as rollback already does through
   `required_pages` (`tmemory.rs:128-141`).
2. Apply the image with the highest version. Full images make lower versions
   redundant.
3. Flush and fence the homes.
4. Retire every redo chunk.
5. Only then admit transactions.

Why this is correct:

- **Idempotence.** Applying a full image twice, or after a partial apply, gives
  the image. A crash during recovery repeats recovery over the same set.
- **Partially installed homes.** A crash in P4 leaves any mix of old, new and
  torn granules. Every one of them has a present committed after-image, so
  replay overwrites them all.
- **Retired bodies.** A committed entry whose body is retired was installed
  and fenced before retirement, so `Discard` is right.
- **Order across streams.** Two transactions on different streams that wrote
  the same granule are ordered by granule version. Versions are held in memory
  only (`tmemory.rs:1141-1142`) and restart from zero in a new process
  **(unverified that nothing seeds them)**. Step 4 makes this safe: every body
  that survives into a recovery was written in one process lifetime, because
  recovery retires all of them before the next lifetime starts.

### 5.4 Retirement

Redo chunks join the existing deferred queue with a different trigger. Today
`pending_linear_undo_chunks` moves to `post_commit_linear_undo_chunks` at the
marker (`state.rs:2545-2565`). Redo chunks move to the retirable set only when
`install` returns. The retirement call, the generation check and the retry
loop are reused (`persist.rs:3360-3370`, `state.rs:8977-9050`).

## 6. The in-place object store

Naming: the code already uses "in-place promotion" for promoting an object
while keeping its id (`promotion.rs:11`, `state.rs:8339`). To avoid confusion,
the new thing is the **in-place layout**, and its records are **home records**.

### 6.1 Idea

An object's home is the record published at its first promotion. Under the
versioned layout a later write appends a new record; under the in-place layout
it overwrites the value slots of the home.

Creating a home is therefore a Zero publication: the new record is its own
home, it is unreachable until the marker, and recovery adopts it only if
committed. Only updates use Undo or Redo. This reuses, unchanged:

- the publication path and its marker;
- the committed-winner reduction that maps an object id to its record;
- the mapped-record read path of the object table;
- GC copying, which publishes a new record and so creates a new home.

### 6.2 Home record and allocation

A home record is today's object record in a slot:

```
slot (multiple of 64 bytes, 64-byte aligned)
  TxDataRecordHeader   24 B  immutable  role = ObjectHome, version = home version
  TxObjectHeader       28 B  immutable  version = home version
  [array length]        4 B  immutable  arrays only
  value slots     20 B x n   mutable    overwritten in place
  padding                    zero
```

Both headers stay immutable because recovery requires each to carry the
winner's version (`recovery.rs:1362-1400`). The home version is the record
version assigned at promotion or at a GC copy; it identifies this incarnation
of the home.

Allocation at first promotion: `commit_object_payloads_with` already
distinguishes a first promotion (`pending`) from a write to a persistent
object (`persistent`) at `state.rs:8367-8393`. Under the in-place layout the
`pending` branch publishes the record to the `ObjectHome` stream, and the
`persistent` branch produces an object change instead of a publication (§6.4).

Size classes:

- The slot size is the record length rounded up to 64 bytes. Structs of one
  type share a class; arrays are classed by length.
- 64-byte alignment means a home never shares a cache line with another
  object. A flush of one home touches no neighbour, and a torn write can damage
  only the object being written, whose image repairs it.
- Records larger than a block use a multi-block chunk, as large publications
  do today.
- v1 allocates slots by bumping the stream's `ObjectHome` chunk tail, mixed
  classes in one chunk. This uses the existing one-tail-per-stream allocator
  (`block_region.rs:4349-4446`) with no change.
- v1 does not reuse a freed slot inside a live chunk. Space returns when a
  whole chunk dies or is evacuated, as today (§1.6).

Segregated per-class blocks with free-slot reuse are deferred to the
direct-offset extension (§8.3), for two reasons. Per-class tails per stream
need allocator changes and cost up to one 512 KiB chunk per class per stream.
Slot reuse also needs a way to stop a stale log entry for a dead object from
matching a reused slot; today only whole-block generations guard against that
(`recovery.rs:2153-2165`).

### 6.3 What the object table points to

Nothing changes in type. The slot's `current_record` handle refers to a
`PersistentMapped` record: mapped source, record offset, length
(`object_heap.rs:207-221`). Under the in-place layout:

- The handle is set once at promotion and changes only when GC moves the
  object.
- A committed write bumps the slot's volatile `version`, which concurrency
  control reads (`object_table.rs:49-63`), and leaves the handle alone.
- Readers see the new bytes through the same mapped read
  (`object_heap.rs:1247`).

### 6.4 Object change records

A change is a set of slot ranges of one object, with old and new bytes. In v1
the staged unit is the whole payload (§1.6), so the commit path compares the
staged payload with the home and emits the ranges that differ. Arrays make
this necessary: a one-element write to a large array must not log the array.

```
TxDataRecordHeader
  logical_id   = object granule id (TStruct or TArray domain | object index)
  version      = record version reserved for this write
  kind         = TStruct or TArray
  role         = BeforeImage (Undo) or AfterImage (Redo)
  type_info    = type layout id
payload
  home_version : u32   version of the home record this image applies to
  range_count  : u32
  ranges       : range_count x { first_slot: u32, slot_count: u32 }
  slot bytes   : 20 B x (sum of slot_count), in range order
```

Properties:

- **Location independent.** The target is named by object id and slot index.
  Recovery resolves the id to a home through the winner map, then checks
  `home_version` against the winner's version. A mismatch means the home was
  replaced after the record was written, and the image is discarded.
- **References.** A reference slot holds a stable object id (§1.6). An image
  that contains references is just bytes; it needs no translation and stays
  valid if the referent moves.
- **Idempotent.** Images are physical bytes for whole slots.
- **Versions.** The entry's version comes from the existing reservation
  (`state.rs:8357-8366`). It is above the home version and gives the order
  among images of one object. Recovery must include change entries when it
  recomputes the next record version.

`HomeDomain` for objects: `before_image` reads the ranges from the mapped
home; `write_home` writes them; `persist_homes` flushes the touched cache
lines and fences once; `apply_image` resolves the id, checks `home_version`,
and writes.

### 6.5 Promotion

Promotion itself is unchanged: it runs before the commit, assigns ids and
decides what becomes persistent (`libcalls.rs:1268-1278`). Its output is
consumed differently:

- A newly promoted object: a home publication (Zero), written before the
  marker.
- An existing object that now references a new one: an ordinary change record.

Under Undo the existing home is overwritten before the marker and may briefly
reference an object whose home is not yet durable. That is safe: the writer
owns the object, nothing is committed before the marker, and a crash restores
the before-image. Under Redo the existing home is overwritten only after the
marker, when every new home is durable.

### 6.6 GC

Reachability is unchanged. Trace descriptors and the slot format are the same,
so the collector reads homes as it reads records today.

Reclamation is simpler: an object has one record, so there are no superseded
versions. The obsolete-record cleanup (`object_table.rs:140-146`,
`object_table/record_cleanup.rs`) has nothing to do. Dead objects are
reclaimed by chunk, as today.

The v1 rule is that GC never overlaps a transaction, and it adds one
precondition: **the object change log is empty when a cycle starts**. Before a
cycle is admitted, every undo chunk is retired and every redo image is
installed, fenced and retired. The existing admission hook already drains undo
cleanup at that point (`state/gc_admission_single_version.rs:29-31`). The
precondition means:

- No image ever refers to a home the collector moves or frees.
- No before-image references an object the collector might free.
- The `home_version` check in §6.4 is a guard, not a mechanism that normal
  operation depends on.

Two interactions, resolved in Phase 0
([results](2026-11-14-logging-phase0-results.md) §4-5):

- **Copy certificates: they would fail.** Recovery recomputes the CRC of a
  certificate's destination on every reopen (`recovery/relocations.rs:63-71`,
  `:537-541`), and later cycles carry a certified source forward only if its
  checksum still matches, failing hard otherwise
  (`gc_copy/origin_index.rs:212-215`). A certificate stays authoritative while
  its copy is the object's winner, and in-place writes create no new version.
  **v1 disables compaction for in-place stores** and reclaims only whole dead
  chunks; fragmentation is a result to report. Re-certifying on every in-place
  write is the alternative if compaction is needed later.
- **Commit delta: unused by every durable collector**, including Reference
  (`state/reference.rs:89-108`); it feeds only the in-memory
  `PersistentGcState` (`state.rs:5724-5763`). But `invalidates_reachable_cache`
  is set only for globals, table elements or publications
  (`state.rs:5635-5637`), so **change records must set it**, or an in-place
  reference change would leave a stale reachable set for the sweep.

### 6.7 Recovery

Recovery gains one pass, between the log scan and the object-graph checks:

1. Scan streams as today. `Publication` entries with a home body go through
   winner reduction and yield the id-to-home map. Uncommitted homes are
   discarded; their slots are garbage until their chunk is reclaimed, as
   uncommitted publications are today.
2. Resolve object images:
   - Undo: for each object with loose `BeforeImage` entries, restore the
     oldest needed one, using the same floor rule as tmemory (§1.5).
   - Redo: for each object with present committed `AfterImage` entries, apply
     them in ascending version order. Ranges may differ between images, so all
     are applied, not only the newest.
3. Flush and fence the homes; retire the image chunks.
4. Continue with the existing validation and installation, which now read
   repaired homes.

The pass must run before any step that reads object bodies, because an
unrepaired home may hold torn slots or references to discarded objects.

**Insertion point (Phase 0, [results](2026-11-14-logging-phase0-results.md)
§7).** On the production path bodies are read before
`materialize_reachable_objects`: under offset addressing
`prepare_recovered_direct_chain_install` checks body CRCs
(`direct_chain_recovery.rs:341`, `:373`), and `prepare_durable_gc_recovery`
may retrace a retained cut. Collect images during replay (including the
control-activation branch) and apply them in `open_file_backed_transition_inner`
between recovery and `transition(...)` (`persist.rs:1829-1838`), with matching
points in the native-pmem path (`:1654-1680`) and the test path
(`region_runtime.rs:3730-3733`). Still to check in Phase 4: whether
`restore_control_cohort` or the native `adoption.resume` path
(`store.rs:2344-2377`) reads bodies.

### 6.8 Format binding

Three layers stop a store from being opened under the wrong scheme:

1. **Manifest.** The checked manifest stores a backend tag and the collector's
   recovery-format byte (`reopen.rs:186-187`), and reopening compares them
   (`:229-235`). Formats use values 1-7 (`collector.rs:56-66`). The profile
   goes in the high nibble of that byte:

   | Bits | Meaning |
   |---|---|
   | 0-3 | Collector and addressing format, as today |
   | 4-5 | Objects: 0 versioned, 1 in-place Undo, 2 in-place Redo |
   | 6 | tmemory: 0 Undo, 1 Redo |
   | 7 | Reserved, zero |

   The default profile is all zeros, so existing manifests stay valid and new
   default manifests are byte-identical. No manifest magic change is needed.

2. **Region.** The legacy path has no manifest. The region's metadata
   descriptor table has a `kind` field (`block_region.rs:2762-2769`; the line
   mark kind is at `:2849`). A new descriptor kind stores the profile code. An
   absent descriptor means the default profile.

3. **Records.** Recovery rejects any role, data role or block kind that the
   bound profile does not allow: for example an `AfterImage` entry in an Undo
   store, or an `ObjectHome` block in a versioned store.

## 7. Crash consistency

### 7.1 Arguments

Let a transaction's entries form run R in one stream. C(R) means the last
entry of R has the marker bit durably. Recovery decides C(R) exactly as today.

**Zero.** A body is reachable only through a committed entry. Bodies are
durable before entries, and entries before the marker. If C(R), every body is
durable and adopted. If not, none is adopted. Homes are never overwritten, so
no earlier state can be damaged.

**Undo.** Invariant U: a home differs from its last committed value only if a
durable before-image and entry for it exist in an uncommitted run. Step 1 of
§3.2 establishes U before each home write.
- Crash without C(R): by U, every modified home has a loose before-image;
  recovery restores it. Restoring is idempotent, so a crash in recovery is
  safe. The floor rule skips a loose image that a later commit has superseded.
- Crash with C(R): all home writes were fenced before the marker, so homes
  hold the new values. Before-images are discarded.
- Retirement after the marker removes only images recovery would discard.

**Redo.** Invariant R1: no home is written before C(R). Invariant R2: a redo
body is retired only after the home it describes is fenced.
- Crash without C(R): by R1 the homes are untouched; the images are discarded.
- Crash with C(R): for each change, either the body is present and replay
  writes the home, or it is retired and by R2 the home is durable.
- Replay is idempotent and recovery retires only after its own fence.

**Mixed.** The marker is one atomic 32-byte entry rewrite, and every scheme's
recovery decision is a function of C(R) and its own records. So either every
domain takes its committed branch or every domain takes its uncommitted
branch. The domains' homes are disjoint, so their recovery actions commute.

**In-place objects.** Home creation is Zero and inherits its argument. Updates
are Undo or Redo over slot ranges and inherit theirs, given two further facts:
the id-to-home map comes only from committed publications, and GC does not run
while any image is live (§6.6).

### 7.2 Crash points the tests must cover

A test should crash after each durable step and at each point where a flushed
write may or may not have reached the media, then recover and check both the
committed and the uncommitted outcome.

Per scheme, for a transaction of at least two changes:

| # | Crash point | Expected after recovery |
|---|---|---|
| 1 | After some bodies or images, before the data fence | Old state |
| 2 | After the data fence, before any entry | Old state |
| 3 | After some entries | Old state |
| 4 | Undo: after all entries, before any home write | Old state |
| 5 | Undo: between home writes; a home torn mid-write | Old state |
| 6 | Undo: all homes written, before the marker | Old state |
| 7 | Marker written, not fenced (both outcomes) | Old state or new state, never a mix |
| 8 | Marker fenced, before any post-marker work | New state |
| 9 | Redo: between home installs; a home torn mid-install | New state |
| 10 | Redo: homes installed, not fenced | New state |
| 11 | Retirement in progress: some chunks retired | New state |
| 12 | Redo: a chunk retired before the home fence (fault injection) | Test must detect the violation |
| 13 | Crash during recovery, after some restores or replays | Same as the first recovery |
| 14 | Crash during recovery, between the fence and retirement | Same |

Sequences:

| # | Sequence | Checks |
|---|---|---|
| 15 | In-process abort, then crash | The aborted run restores nothing wrong |
| 16 | Abort of T1, commit of T2 on the same id, then crash | Floor rule: T1's image is not applied |
| 17 | Commit T1, restart, T2 crashes on the same id | Version epoch: T2's image is applied (§9 item 1) |
| 18 | Two streams commit to the same id, crash before either retires | Order by version |
| 19 | Mixed profile: tmemory Redo, objects Undo, a root; crash at points 1-11 | Atomic across domains |
| 20 | Transaction with only one domain present | Marker falls on that domain's last entry |

In-place objects:

| # | Case | Checks |
|---|---|---|
| 21 | Promote a new object and link it from an existing one; crash before the marker | No reference to the discarded object survives |
| 22 | Update one slot of a large array | The image holds one range |
| 23 | Update, GC with compaction, update again, crash | `home_version` guard; change log empty at GC start |
| 24 | Reopen under each other profile | Rejected by manifest, by region descriptor, and by record check |
| 25 | Uncommitted home left in a chunk | Not adopted; chunk reclaimable |

Test vehicles:

- The recording backend already asserts exact event order
  (`persist.rs:3938-3950`). Extend its event enum with the new stream and role
  values and assert the orders in §3.
- The file-backed crash-image tests around `persist.rs:8513-8620` enumerate
  recovery outcomes; add the points above.
- The lazyfs harness (`docs/shisoft/2026-11-14-lazyfs-file-backend-failures.md`)
  covers unflushed-write loss on the file backend.

### 7.3 TLA+

A model is warranted, but a small one.
`experiments/transaction-components/models/SwitchablePolicies.tla` already
models Zero, Redo and Undo for one domain with atomic durable facts, one
crash, and faults such as `EarlyDecision`, `NoUndo` and `NoRedoReplay`
(lines 4-8, 46-72, 87-96). The scheme arguments in §7.1 are those of that
model. What it does not cover is what this design adds:

1. Two domains with different modes under one decision.
2. Retirement as an action, with faults for early retirement.
3. A second transaction and an abort on the same id: the floor rule and the
   version-epoch reset.
4. A second crash, during recovery. The model allows one (`~crashed`, line 82).
5. A home replaced by GC between transactions: the `home_version` guard and
   the empty-log precondition.

I propose one new module, `MixedLogging.tla`, beside the existing one and run
by the same `check.py`, with one safe configuration per profile and one
failing configuration per fault. Torn writes, CRCs and allocator reuse stay
out of the model and in the Rust crash tests.

## 8. Extensions

The v1 restrictions are single version, object-table addressing, and
exclusive GC. The interface keeps each extension open through three points:
`RetireWhen` is an enum that can gain triggers; images address objects by id
and slot, not by byte; and the driver, not the scheme, decides when homes are
written.

### 8.1 MVCC

Problem: an in-place write destroys the version an older snapshot reads.

- **Undo as the version store.** The before-image is the previous version.
  Step one keeps it in memory: at `write_home`, copy the before-image into the
  existing volatile version chain (`transaction/mvcc/version_chain.rs`), so
  durable retirement stays `AtMarker`. Snapshots do not survive a crash, so no
  durable version is needed.
- **Durable variant.** Add `RetireWhen::SnapshotHorizon`: an undo chunk is
  retired when no snapshot is older than its commit. The record gains a commit
  timestamp and a predecessor pointer, as direct-offset version records
  already have (`persist.rs:3801-3813`). This matters only if versions must
  outlive memory.
- **Redo.** The home lags: install is deferred until no snapshot needs the
  home's version, and the newest version is read from the image. This needs a
  read path through unretired images, which is also what deferred install
  needs for performance.
- Interface change: `HomeDomain` gains `read_version(id, snapshot)`; the
  driver gains a horizon input for retirement. `LoggingScheme` is unchanged.

### 8.2 Concurrent GC

Problem: interleaved and parallel collectors trace a captured graph whose
records must stay readable and unchanged (`collector.rs:90-96`). An in-place
write alters a captured record.

- **Undo.** The before-image is snapshot-at-the-beginning data. For the first
  write to an object after capture, keep its before-image until marking ends
  (`RetireWhen::GcCycleEnd`). The collector reads a captured object as the
  home with retained before-images applied. Later writes in the same cycle
  need no retention. For `ParallelSnapshot`, the lookup from object to
  retained image must be readable by tracer threads without blocking writers.
- **Redo.** The after-image does not preserve the old value. Redo needs one of:
  - deferred install for captured objects until marking ends, with reads
    through the image index; or
  - a before-image logged on the first write per cycle, which makes that
    write Undo plus Redo.

  The first fits Redo's natural direction and shares its read path with §8.1.
- **Moving.** A concurrent move of a home with live images needs the images
  re-bound. Images name object ids, so re-binding is the `home_version` field
  alone. The empty-log precondition is then replaced by a per-object rule.
- Interface change: a retention query from the collector to the driver, and
  the new `RetireWhen` variant.

### 8.3 Direct offsets

Problem: references become physical offsets, and the object table is no longer
on the read path.

- In-place homes suit direct offsets well: a home does not move on write, so
  an offset stays valid across updates. The versioned layout has to publish a
  version chain to achieve this (`persist.rs:3775-3845`).
- This is where segregated size-class blocks and free-slot reuse belong (§6.2).
  A non-moving collector frees slots in place. The slot gains a generation in
  its header so a stale reference or log entry cannot match a reused slot.
- Images keep slot indices but name the home by offset and generation instead
  of id and `home_version`. Reference slots inside images hold offsets; they
  stay valid because homes do not move. If a moving epoch is used, the
  empty-log precondition covers it.
- Interface change: `ImageHeader` carries a home identity that is either
  (id, version) or (offset, generation). `LoggingScheme` is unchanged.

## 9. Phased plan

Effort is in working days for one person who knows this code, including tests.
The ranges are estimates from reading, not from a prototype.

| Phase | Content | Effort | Exit test |
|---|---|---|---|
| 0 | Verify the unverified items (§10). Decide flush precision. Add a DAX backend to the benchmark harness. | 3-5 | Written answers; harness runs tmemory on fsdax |
| 1 | `logging` module, traits, `CommitLog`. Move the Zero and Undo paths behind them. Rename roles. | 4-6 | Existing suite passes; recorded event orders identical; a default store image is byte-identical |
| 2 | `TransactionLoggingProfile`, features, validation matrix, manifest nibble, region descriptor, record-level rejection. | 2-3 | Every row of §4.3 has a test |
| 3 | tmemory Redo: record, split install, recovery replay, retirement. | 5-8 | Crash points 1-3, 7-14, 17-18 pass on file backend |
| 4 | In-place layout with Undo: `ObjectHome` stream and kind, promotion fork, slot-range images, object `HomeDomain`, recovery pass, GC precondition. | 10-15 | Crash points 1-8, 13-16, 21-25; GC integration tests under the Reference collector |
| 5 | In-place Redo. | 3-5 | Crash points 9-12, 19 |
| 6 | Batched Undo ordering as a separate option; flush counters. | 2-4 | Event-order tests for the batched form |
| 7 | `MixedLogging.tla` and configurations. Can run beside phases 3-5. | 3-5 | Safe configurations pass; fault configurations fail as expected |
| 8 | Object workloads in the harness; Optane runs; write-up. | 5-8 | Result tables for §9.2 |

Total: 37-59 days. Phases 1-3 give the tmemory comparison on their own and
are the lowest-risk first deliverable. Phase 4 carries most of the risk.

### 9.1 Test plan

- **Phase 1 regression.** No new behaviour, so the bar is equality: event
  sequences, log entries (`durable_log_entries_for_test`, `state.rs:2568-2573`)
  and store bytes for a fixed workload.
- **Unit.** Scheme `recover` tables; image encode and decode; slot-range
  diffing; profile encode and decode.
- **Crash.** §7.2, each point for each scheme and for the mixed profile.
- **Integration.** Existing transaction and GC suites run once per profile.
  The in-place profiles run only the suites their restrictions admit.
- **Model.** §7.3.
- All builds and tests run on the Optane server, not locally.

### 9.2 Benchmark axes

The harness is `scripts/transaction-cc-bench.py` with
`transaction/benchmark/`. It varies policy, backend, workload and workers
(`benchmark/config.rs:9-36`). Its workloads are 8-byte read-modify-write
operations on tmemory, and its backends are `Vmemory` and `FileBacked`
(`:9-14`).

Additions needed:

- A `logging` axis in the request and the cell spec, taking a profile.
- A `DaxPmem` backend, using the existing fsdax config
  (`config.rs:373-382`).
- Object workloads: struct field update, array element update, allocation
  and link, read-mostly traversal.
- Counters per commit: fences, flush calls, bytes flushed, log bytes appended.

Axes:

| Axis | Values |
|---|---|
| Scheme | tmemory: Undo, Redo. Objects: Zero (versioned), Undo, Redo (in-place) |
| Backend | Volatile (no-durability baseline), file-backed, Optane fsdax |
| Write-set size | 1, 4, 16, 64 granules or objects per transaction |
| Object size | Structs of 2, 8, 32 fields; arrays of 64, 4096 elements |
| Update density | 1 slot, 25 %, 100 % of an object |
| Read/write mix | Read-only, 10 %, 50 %, 100 % writes |
| Workers | 1, 2, 4, 8, 16 |
| Undo ordering | Per-change (today) and batched |
| GC interval | As today (`gc_commit_interval`), for space and reclamation cost |

Metrics: throughput; commit latency at median and 99th percentile; fences and
flushed bytes per commit; log bytes per commit; space on media relative to
live bytes; GC time per reclaimed byte; recovery time against unretired log
length.

Expected shape, to be tested and not assumed: Zero pays in space and GC but
has the shortest write path for whole-object writes; in-place Undo and Redo
win when updates are sparse in large objects; Redo has fewer ordering points
before durability than Undo.

## 10. Open questions and risks

Ordered by how much they could change the plan. Items 1-8 were settled in
Phase 0 ([results](2026-11-14-logging-phase0-results.md)); each carries its
outcome.

1. **Granule versions reset on restart.** Versions live in memory
   (`tmemory.rs:1141-1142`), and I found no code that seeds them from the log
   after reopen. The undo floor rule compares versions across the whole log
   (`recovery/undo_recovery.rs:35-39`). A committed entry from an earlier
   process could then suppress a needed rollback from a later one (crash
   case 17). This concerns today's Undo path, not only this design. Phase 0
   should write that test first. If it fails, the fix is to seed versions
   from the recovered floors, or to retire all undo history at recovery as
   §5.3 does for Redo.
   **Outcome: confirmed and fixed.** Two-granule cut tests tore after a
   restart (4 of 88 cuts) in both visibility modes. Reopen now seeds every
   granule version to the highest undo version in the log, committed or
   pending (`TMemory::granule_version_floor`).

2. **Whole-chunk flushes.** Every data flush covers at least 512 KiB and every
   log flush a full block (§1.1). On DAX that is about 8192 CLWB instructions
   per flush. Until flushes cover only the bytes written, scheme differences
   on Optane may be lost in that fixed cost. I recommend fixing this in
   Phase 0 and reporting results only with range-precise flushes.
   **Outcome: confirmed** (240 µs per whole-chunk CLWB; 2 MiB flushed per
   8-byte commit) **and fixed**: flushes write back only lines stored to since
   their last flush, tracked per backing (`block_region/dirty_lines.rs`).

3. **No Optane path for tmemory.** Checked native storage rejects tmemory
   (`reopen.rs:68-72`) and the harness lacks a DAX backend. The tmemory
   comparison must run through the legacy DAX config. Phase 0 adds the
   backend; the alternative is lifting the checked-storage restriction, which
   is a larger change.
   **Outcome: done** through the runtime's native storage transition. It also
   exposed an Optane vendor-check bug (`0x8086` only; real DCPMMs report
   `0x8089`), now fixed.

4. **Copy certificates and in-place writes** (§6.6). If retained certificates
   are re-validated against bodies, compaction is off for in-place stores in
   v1 and fragmentation becomes a result to report.
   **Outcome: they are re-validated; compaction is off in v1** (§6.6).

5. **GC commit delta** (§6.6). Whether the Reference collector depends on the
   per-commit delta built from publications.
   **Outcome: it does not**, but change records must set
   `invalidates_reachable_cache` (§6.6).

6. **Concurrency control.** Under Undo, a home holds uncommitted bytes before
   the marker; under Redo it may be half-installed just after. Lock-based
   policies keep readers out because the writer owns the object
   (`state.rs:5080-5086`). I did not verify how the optimistic and timestamp
   policies read objects, so v1 rejects them. If their validation already
   covers this window, the restriction can be dropped.
   **Outcome: keep the rejection.** Their object reads are unserialized
   against commit (no granule owner), so code could run on a torn home before
   validation rejects it.

7. **Recovery ordering for in-place repair** (§6.7). The repair pass must run
   before anything reads object bodies. Recovery is spread over many modules
   (`vm/memory/tmemory/recovery/`, `transaction/persist/`), including control
   capture and retained cuts that I read only in part. Finding the right
   insertion point is the main unknown in Phase 4.
   **Outcome: located** (§6.7). All reopen paths now repair before any body
   read: file-backed, native PMEM, the test path, and pending recovery. The
   native PMEM path was missed at first and fixed with a crash test on Optane
   (Phase 0 results, "Closure").

8. **Stream-id range.** The two new stream tags need ids at or below
   `0x1fff_ffff` (§2.5). Reserved streams sit just under that
   (`recovery/closed_cuts.rs:232`). Confirm that no allocated id exceeds it.
   **Outcome: refuted**; application ids are `0x2000_0000`-`0x3fff_ffff`.
   §2.5 now uses the one free 2-bit tag for after-images and keys home chunks
   by block kind.

9. **Log growth with a slow retirer.** Retirement is best effort. Under Redo a
   stalled retirer lengthens recovery; under Undo it only costs space. A bound
   on unretired redo bytes, forcing synchronous retirement, may be needed.

10. **Space left by uncommitted homes.** An aborted promotion leaves a dead
    slot until its chunk dies. Abort-heavy workloads on the in-place layout
    may need a chunk-local rollback of the tail.

11. **Synchronous Redo undersells Redo.** With install inside the commit, Redo
    saves ordering points but not home writes. Its usual advantage, moving
    home writes off the commit path, needs reads through the log. The thesis
    should either add deferred install (it shares its mechanism with §8.1 and
    §8.2) or state plainly that the Redo measured is the synchronous form.

12. **Slot-range diffing cost.** Comparing a staged payload with the home is
    linear in object size. Field-level staging would avoid it but changes the
    staging model (`state.rs:1281-1283`). Measure before deciding.

13. **Scope of "configurable".** Roots and size records stay Zero. If the
    thesis text is read as every domain being configurable, either say so
    explicitly or add an in-place root slot later; the interface allows it.
