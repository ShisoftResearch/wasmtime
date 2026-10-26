# Durable transactional GC: implementation and validation

Date: 2026-10-23.

Historical DGC1 implementation snapshot. The subsequent paged implementation,
current validation, and remaining limits are documented in
[Paged transactional GC](2026-10-23-paged-gc-validation.md).

Implemented in `.worktrees/persistent-gc`, based on commit `517be9f314`.
The worktree is detached and changes are uncommitted. Sol workers implemented
the storage, collector protocol, bounded scanner, and runtime integration;
coordination included interface review, integration tests, and full library
regression runs.

This is the first **quiescent** implementation of the
[persistent GC design](2026-10-21-transactional-gc-meeting-design.md).
It makes tracing progress durable, batched, and resumable. It does not yet
provide online collection or bounded total disk usage and pause time.

## Public API

With the `transaction` feature, a Store configured with checked file-backed
module storage exposes `Store::transaction_persistent_gc`. At a quiescent host
boundary, after existing storage setup:

```rust,ignore
use wasmtime::TransactionPersistentGcConfig;

let budget = TransactionPersistentGcConfig {
    slice_bytes: 64 * 1024,
    slice_work: 1024,
    slices_per_batch: 8,
    max_slices: Some(32),
};

loop {
    let report = store.transaction_persistent_gc(budget)?;
    println!(
        "epoch={}, complete={}, batches={}, metadata_bytes={}",
        report.epoch,
        report.complete,
        report.durable_batches,
        report.durable_metadata_bytes,
    );
    if report.complete {
        break;
    }
    // Schedule another maintenance call. Transactions and instantiation
    // remain blocked until this cycle completes, including after a restart.
}
```

The default configuration uses these byte/work/batch settings with no
invocation slice limit. `max_slices` counts scan slices and checkpoint
chunks/manifests. Slice bytes must be at least 20; work and slices per batch
must be nonzero. The report also includes marked-object count, retired chunk
IDs, and whether recovery required the legacy reachability trace.

The API requires no active transaction, live or suspended guest frames, or
other attached Store. Attachment tracking includes previously attached region
runtimes across workspace switches. The caller must maintain exclusive access
to the checked storage files. Invalid budgets fail before starting a cycle.

## Collection and persistence

1. Capture a fixed root manifest at a quiescent boundary. Include durable
   targets retained by host references, globals, tables, elements, and ordinary
   GC references. Follow volatile objects to durable targets without making
   those volatile objects persistent.
2. Persist the manifest, the compact per-stream application commit frontier,
   and the allocation high-water mark. The root manifest must fit in 64 KiB;
   oversized manifests are rejected before starting a durable cycle.
3. Scan roots and object fields using byte/work budgets. Array scans retain
   their field cursor; inspecting a slot does not decode the entire array.
4. Coalesce discoveries and cursor/completion changes into progress batches.
   Flush at the slice-count, encoded-byte, or work threshold. The protocol uses
   a 64 KiB batch payload limit and a 16 Ki work limit in addition to the public
   configuration. The synchronous runtime does not enforce a wall-clock timer.
5. Publish periodic checkpoints every 64 durable batches. Each checkpoint
   chunk or manifest consumes a maintenance slice. Only a committed final
   manifest makes the completed liveness set authoritative.
6. Remove dead object-directory entries, tombstone their handles, and rebuild
   reusable holes. Retire whole-dead chunks when no current object or metadata
   winner needs them. Retain mixed chunks conservatively.

GC records use a new role in the **existing main transaction log and object
data storage**, not a separate GC journal. The GC append path writes and fences
data, then appends and fences its committed log entry; it does not overwrite
the final commit marker in place. Recovery validates checksums, identities,
generations, epoch/sequence ordering, and transaction boundaries. GC records
do not become application object versions.

Persisted progress is compact: discovered/completed identities and cursors
determine pending work, so there is no redundant persistent queue. The runtime
does not persist a full copy of the object directory or version map. Its
per-stream application frontier counts committed application transactions,
excluding GC-only transactions, even when application data chunks have been
retired. The allocation high-water mark prevents dead high-numbered identities
from being reused after reopening storage.

`durable_metadata_bytes` measures appended GC payloads only. It excludes log
framing, backend metadata, filesystem writes, and device write amplification.
The implementation does not establish that every write in the existing
storage backend is sequential.

## Crash recovery and safety

Unfinished collection is recovered before graph filtering. Recovery restores
source object winners, checks the application frontier, and blocks mutation
until the same cycle finishes. A committed batch is replayable; uncommitted
working progress can be repeated. An uncertain append outcome requires replay
before further collection. Duplicate records are checked for consistency.

Checkpoint publication tolerates interruption: an incomplete new checkpoint
does not supersede earlier durable progress. The protocol supports recovery
from a selected complete checkpoint and its later tail. The current runtime
still retains and reads historical GC records from the main log.

A completed checkpoint with an unchanged application frontier allows reopening
without another full reachability trace. If application commits followed the
checkpoint, recovery safely uses the existing reachability fallback. Index
reconstruction is still needed; avoiding a graph trace does not avoid storage
recovery work.

In-process cleanup failures keep the cycle pending for retry. After restarting
from a completed liveness checkpoint, unfinished physical cleanup can be
deferred to a fresh collection cycle rather than using stale cleanup decisions
after later application changes.

Chunk retirement protects current nonobject metadata as well as object and GC
records. In particular, an old object chunk cannot be retired merely because
its objects were copied if it still holds the current root publication. The
existing evacuation regression was corrected to require that root's recovery
and retain its chunk. A separate superseded-root case still verifies retirement.

## Validation

Both full library suites passed on the final Rust sources:

| Configuration | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Default features | 1,301 | 0 | 9 |
| Default features plus `transaction-mvcc` | 1,440 | 0 | 9 |

Commands, run from this worktree:

```sh
cargo test -p wasmtime --lib --offline -j 4 -- --test-threads=4
cargo test -p wasmtime --lib --features transaction-mvcc --offline -j 4 -- --test-threads=4
```

Captured output is in `/tmp/persistent-gc-default-final.log` and
`/tmp/persistent-gc-mvcc-final.log`. These are library suites, not a claim that
every test in the entire Wasmtime workspace ran.

Coverage added for this implementation includes:

- Protocol: all 4,096 three-node graph/root combinations and committed crash
  prefixes; cycles, aliases, large arrays, full-width identities, bounded
  batches/checkpoints, corruption, sequence gaps, duplicate replay, uncertain
  sink outcomes, and interrupted checkpoint publication.
- Scanner: typed struct/array slots, null/scalar fields, invalid shapes and
  references, insufficient budgets, and actual record-range read sizes.
- Storage: main-log GC recovery and isolation from user objects, torn or
  corrupt records, transaction-boundary collisions, and safe metadata retention.
- Public Store API: mutation exclusion, peer Store exclusion, host-held
  references, invalid budgets, checked storage requirements, reopening a
  partially scanned array with tighter batching, completed-checkpoint fast
  recovery, later application writes, and allocation high-water preservation.
- Process crashes: repeated subprocess exits during collection, skipping
  destructors, followed by successful recovery and completion. The child helper
  is marked ignored for ordinary enumeration but explicitly executed three
  times by its parent test.

Selective Rust formatting checks and `git diff --check` are part of the final
handoff checks. Existing unrelated ignored tests are not claimed as passed.

## Remaining work toward the full design

- **Online collection:** the graph is frozen while a cycle is pending. Allowing
  application transactions between slices requires an explicit snapshot,
  version-retention, and mutation/publication barrier protocol.
- **Fully bounded maintenance:** tracing and checkpoint writes have budgets;
  root capture, recovery/index reconstruction, and physical cleanup do not yet
  have equivalent end-to-end bounds. Large root manifests are capped rather
  than paged.
- **Mixed-chunk cleaning:** relocate live records and current metadata with
  bounded work, publish their new locations durably, then retire the old chunk.
  The current collector retains such chunks.
- **GC-log retirement:** safely truncate or compact historical progress and
  checkpoints once a recoverable replacement is durable. Records containing
  GC metadata are currently retained, so long-run storage consumption is not
  bounded by this implementation.
- **Recovery after later commits:** add a proven incremental publication/delta
  protocol if avoiding the safe full-trace fallback is required.
- **Performance evidence:** measure bytes written and pause/recovery latency
  on the actual persistent storage hardware; functional tests do not establish
  SSD endurance or sequential-I/O performance.
