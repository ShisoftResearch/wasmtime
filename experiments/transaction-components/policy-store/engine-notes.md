# File-backed policy engine

`engine.rs` implements the shared `types.rs` contracts using only stdlib file I/O.
It is an isolated policy experiment, with no Wasmtime runtime or actual GC
integration. The parent owns the CLI, Finder/index, integration harness, and TLA.
No upstream action or commit is part of this work.

## API and ownership

`DiskStore::create(&Path, &[Record])`, `open(&Path)`,
`open_with_crash(&Path, Option<usize>)`, `commit(LogMode, &[(u64,[u64;2])])`,
`abort` with the same arguments, `capture_e() -> Result<u64>`,
`read_e(cut,id) -> Result<Option<Record>>`, `stats`, `reset_stats`, and
`set_crash_after` are available. `ObjectSource` implements streaming `scan`,
validated `read_at`, and `quiescent`.

One exclusive writer/process is an assumption, not an OS lock implementation.
The directory must have no concurrent reader/writer modifying these files.
Initial IDs must be unique, with `tx=0`; initial versions and fields are preserved.
Creation uses exclusive file creation and does not overwrite an existing store.
Interrupted creation is not resumable unless initialization was accepted; use a
fresh directory after an unsuccessful create. Empty initialization is supported.
Updates cannot insert/delete objects, resize them, repeat IDs, or overflow versions.
Unknown or duplicate IDs fail before transaction writes. Empty transactions work.

No retained object-ID-to-location map exists in DiskStore, including recovery.
There are transaction/cut ID sets, one transaction's journal target/image vector
while recovering, and operation-local update target vectors. Initial/update ID
sets only detect duplicates and are dropped after that operation. Target finding
uses repeated streaming winner scans; E capture also uses repeated winner scans,
with no capture-wide ID set. Winner order is `(version, tx, physical offset)`.
The parent must refresh its Finder after commit, especially after Undo overwrites.
A physical offset is not an enduring version identity.

## Feature and module contract

`engine/logging/{zero,redo,undo}.rs` are independently gated by `logging-zero`,
`logging-redo`, and `logging-undo`. Each implements the internal `LoggingPolicy`
contract: `transact` owns the complete physical write/sync order, `repair` owns
unfinished transaction recovery, and `images_complete` / `valid_image` own image
requirements and validation. `CompiledPolicy` uses enum dispatch with direct
concrete calls; disabled modules and their algorithms do not compile. The engine
retains framing, scanning, quarantine, crash hooks, acceptance authority, snapshot
handling, and common transaction lifecycle validation. No public signature or
shared type changes are needed.

Explicit commit/abort selection calls `ensure_compiled` before target reads,
transaction ID allocation, quarantine, or writes. Recovery first reads every
complete journal frame and checks every user BEGIN mode, including finished
transactions, before any truncation or recovery mutation. Unavailable histories
are rejected without changing either file. Mixed user modes require all those
implementations to be enabled (normally `comparison`). There is no fallback
recovery implementation for disabled modes.

Transaction zero is strict common initialization: its first BEGIN uses wire mode
zero, its targets describe consecutive initial slots, and it has no value images.
Its creation and accepted-home validation do not invoke the zero module. Thus
redo-only and undo-only builds can create/reopen stores without `logging-zero`.
The v3 wire identifiers and valid existing histories remain unchanged.

## Files and format

`home.v3` contains authoritative fixed 80-byte home frames. `journal.v3` is the
single combined transaction and E journal; there is no separate GC log.
Home magic is `PSTOREH3`; journal magic is `PSTOREJ3`. Frames contain eight
little-endian u64 payload words and a 64-bit FNV-1a checksum covering magic/payload.
Journal kinds distinguish begin, target, value image, commit, done, snapshot begin,
snapshot row, and snapshot end. This is a distinct format with no backward reader.
Checksums detect ordinary corruption; they provide no adversarial authentication
or collision-free guarantee.

Each transaction records its mode and target count. Target entries carry locations,
IDs, and versions, without field values. Image entries carry complete before/after
records. Recovery validates framing, transaction sequence, image association,
decision completeness, and E framing. It retains no object index.

## Ordering and acceptance

All file ordering boundaries use `sync_data`. File creation additionally syncs
the directory using `sync_all`, after the new files are synced. Successful commit
means the accepted decision and installed homes are durable under the filesystem's
sync contract. The caller must durably provision the parent directory hierarchy;
creation syncs the store directory entries, not every newly created ancestor.
A valid commit frame found after an interruption is accepted even
if the caller never received success (including interruption before decision sync).

* Zero writes target metadata, syncs the journal, appends new authoritative
  home versions, syncs home, writes/syncs COMMIT, then writes/syncs DONE. There is **no extra value
  image journal**, but there is transaction metadata logging and authoritative COW.
* Redo appends target metadata and AFTER images, syncs journal, writes/syncs COMMIT,
  then appends and syncs home installations, then writes/syncs DONE. An accepted
  unfinished transaction is replayed from those immutable images.
* Undo appends target metadata and BEFORE images, syncs journal, overwrites the
  scanned current winners in place, syncs home, writes/syncs COMMIT, then
  writes/syncs DONE. Unaccepted transactions restore before images and sync home.
  Accepted unfinished Undo requires its complete durable new home records.

Compiled modes can mix per transaction, including after reopen. Redo uses append home
installation; Undo alone overwrites slots. Old COW versions may therefore be
obsolete scan candidates. Scans emit only accepted transaction IDs; they may emit
several accepted versions of a logical object, as the shared contract permits.

`abort` follows preparation and deliberately exercises unaccepted home writes for
Zero and Undo. Undo restores the original homes before DONE; Zero leaves ignored
unaccepted versions. Redo abort writes its proposed images but never installs home
(the journal itself is the practical unaccepted-write exercise for Redo).
There is no API to abort an accepted transaction. Any mutation I/O error leaves the
store quarantined, even when acceptance is uncertain; reopen performs recovery.
Read frame I/O/checksum errors also quarantine. A quarantined store rejects normal
reads, E captures, commits, and aborts; `quiescent` is false.

## Recovery and E

Recovery streams the journal, retaining only active transaction entries and global
accepted transaction/cut sets. DONE transactions do not replay: replaying an older
Undo/Redo transaction would clobber newer transactions. The one-writer ordering
ensures at most one unfinished transaction at the tail. An unaccepted Undo restores
all available before images (home writing cannot start until every image is
synced). An unaccepted Zero/Redo discards its appended home suffix. Rollback syncs
home before truncating the transaction journal suffix, so interrupted rollback can
repeat safely. Accepted Redo replays all images and syncs before DONE; accepted
Zero/Undo validate their target homes before DONE. Repeated recovery interruption
is supported.

After the read-only availability preflight, an incomplete final journal frame is truncated to the preceding frame and synced.
A complete frame with bad magic/checksum or invalid semantics fails closed, even
at EOF. Recovery never treats a corrupt complete record as a harmless tail.
It validates remaining home frames and re-scans all accepted target metadata to
ensure the same ID still occupies each target at an equal/newer accepted version.
Missing committed data fails instead of silently selecting an older candidate.
Finished Redo data loss is also an error; only unfinished Redo is replayed.
A torn home overwrite is repairable for unaccepted Undo via its before image;
corrupt accepted authoritative frames fail closed.

E capture copies each live winner into snapshot row frames in the same journal,
then writes the row-counted snapshot end and syncs. It is serialized with the
writer. Snapshots survive later in-place Undo writes and reopen. An interrupted
capture without a complete END is removed as a whole before subsequent writes;
an END present after interruption makes the cut visible on reopen. Unknown or
incomplete cuts return errors; missing IDs in a valid cut return None.
Snapshot copies are an explicit O(live objects) space cost with potentially
quadratic scan work, rather than a claim of zero-copy GC preservation. No
compaction, reclamation, retention limit, or hardware persistence proof is supplied.

## Counters and faults

Counters measure actual successful `File::write` bytes, including 80-byte framing.
`data_bytes_written` counts authoritative home writes; `value_log_bytes` counts only
Redo AFTER/Undo BEFORE image frames; `metadata_log_bytes` counts all other journal
frames, **including E snapshot copies**. The shared IoStats has no separate E byte
field: measure capture's counter delta separately, and reset counters after common
initialization/capture for per-commit comparisons. Zero has zero value-log bytes.
`recovery_bytes_written` is a subset of write bytes, not an additional category.
`syncs` counts successful sync calls; truncations contribute a hook step and sync
but zero byte writes. `bytes_read` counts actual read bytes; `records_scanned`
counts home candidates examined during object/winner scans. These are generic File
operations, not device traffic, cache misses, or media write amplification.

Hooks run AFTER every successful physical write (including a short write), file
sync, or truncation. Counters advance before the hook. Faults are disabled by
default; `set_crash_after(Some(n))` resets steps to zero and exits the process with
86 at the nth subsequent step (1-based). `None` disables exit and also resets steps.
`reset_stats` resets every counter including steps, but does not disable a hook.
`open_with_crash` starts recovery with steps zero and enables the same hooks.
Read/seek/metadata operations do not trigger hooks. Process-exit enumeration tests
ordering/interruption handling; it does not emulate kernel power loss, arbitrary
sector tears, or dishonest filesystem sync acknowledgements.

## Local validation

Unit tests in `engine.rs` iterate `LogMode::compiled()`; Undo-specific torn-home
repair is cfg gated. The ignored subprocess helper remains
`engine::tests::crash_worker`. Coverage includes compiled-mode histories/reopen,
stable E snapshots, unknown/duplicate IDs, byte accounting, journal tails and
corruption, missing accepted homes, quarantine, every transaction/capture
write/sync interruption, and repeated recovery interruptions. Specialized tests
also check explicit disabled-mode rejection and finished/unfinished unavailable
histories with partial tails, asserting both files remain byte-for-byte unchanged.

Current package validation uses indexed finding exclusively. The default
`cargo test --offline --locked` run passes 18 tests and ignores two subprocess
helpers. `cargo test --offline --locked --features comparison` passes 39 tests
across the file-store and three auxiliary probe harnesses, with the same two
ignored helpers. The crash matrices invoke both helpers explicitly.

Focused engine coverage within those runs is 6 passed / 1 ignored in the default
Zero build and 7 passed / 1 ignored in comparison. Redo and Undo specialized
profiles use `logging-redo,object-table-indexed` and
`logging-undo,object-table-indexed` respectively. The active feature matrix tests
13 supported builds, 10 invalid feature compositions, 9 unavailable-history cases,
172 total refusals and the nine-row logging comparison. It checks refusal before
mutation, source isolation and an unchanged Cargo.lock; all checks pass.

See [the package guide](README.md#current-validation) for reproduction and the
outer runner's indexed CLI and existing model checks. Frozen `evidence/` and
`feature-evidence/` record historical configurations and are unchanged.
