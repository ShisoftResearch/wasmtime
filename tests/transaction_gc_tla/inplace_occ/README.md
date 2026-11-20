# In-place homes under optimistic validation and timestamp ordering

Model of item C of `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md` ("Item C: in-place
homes with optimistic and timestamp-ordering policies"): Undo and Redo homes with a
concurrency-control policy whose reads do not exclude a committer, single-version and MVCC.

## What is modelled

- Two objects `o1`, `o2`; three transactions, each run once. Every transaction reads both
  objects; T1 writes `o1`, T2 writes `o1` and `o2`, T3 only reads. This gives two writers of one
  object (per-object commit order, R10), an rw conflict (T1 reads `o2`, T2 writes it) and a
  read-only reader that overlaps both. A write is a read-modify-write (the write set is in the
  read set, as `acquire_granule_write` makes it).
- **Homes** hold a value or `TORN` while being written; `hw` counts home mutations, and a
  home read is two steps (`Home1`, `Home2`) that return `TORN` if any mutation overlapped.
- **Version store chain** per object, newest first, entries `(writer, Pending|Committed,
  stamp, InHome|value)`, and a shard generation `gen` bumped by every chain mutation. Undo:
  `UndoRegister` pushes a pending `InHome` head and freezes the committed head into the
  pre-image, then `HomeBegin`/`HomeEnd` write each home, `UndoLp` stamps, and single-version
  drops the pre-images and releases the collapsed chain (`publish_object`,
  `release_collapsed_object`). A writer may fail before its commit point (`UndoFail`):
  `RestoreBegin`/`RestoreEnd` restore each written home, then `UndoFlip` pops the pending head
  and re-marks the pre-image `InHome`. Redo: `RedoRegister` pushes a pending image above the
  base, `RedoLp` stamps it, and `InstallBegin`/`InstallEnd` (shard write lock held; generation
  bumped before the write and after the flip) install the newest committed image the MVCC
  horizon allows, at any later time (the committer, another Store's service point, or after a
  pin). `RedoFail` drops the pending entries.
- **Validated current reads** (single-version, the mechanism under test): `Acquire` records the
  CC version, `Gen` loads the generation, `Probe` takes the newest committed entry under the
  shard read lock (blocked while an install holds the write lock): a value entry is the answer;
  `InHome` or no chain goes to the home read; `Home2` re-checks the generation and retries on a
  change.
- **MVCC snapshot reads** (`SnapRead`): one step under the domains and shard read locks, the
  entry visible at the snapshot (the code's `InPlaceStore::select`; the two-source composition
  with the MVCC domains is modelled in `inplace_version_store/InPlaceMvcc*.tla`).
- **Commit latch** (`Latch`, the certification permit): shared on reads, exclusive on writes,
  all or nothing; released after the CC version bump (single-version) or after the stamp
  (MVCC). **Validation** (`Validate`): single-version, recorded version == current version for
  every read; MVCC, newest committed stamp <= snapshot for every read and write (first committer
  wins). An MVCC read-only transaction commits without certification.

## Invariants

| Invariant | Meaning |
| --- | --- |
| `NoTornRead` | no read returns `TORN` (a doomed transaction never decodes a torn record) |
| `ReadsCommitted` | every value a read returns is committed when it is returned (no dirty read, also for a transaction that later aborts) |
| `Serializable` | a transaction that passes validation read the newest committed value of every object, and a writer overwrites the value it read (no lost update); the latch keeps both true until it releases, so commit order is a serial order |
| `StampOrder` | R10: committed stamps strictly decrease along every chain |
| `SnapshotReadsCorrect` | MVCC: a snapshot read returns the value committed as of its snapshot |
| `QuiescentUndoHome` | an Undo home not being written by an uncommitted writer holds the newest committed value |

## Cases (`./check.py`; logs and `evidence/checks.json`)

| Case | Flag removed | Expected |
| --- | --- | --- |
| `safe_undo`, `safe_redo` | - | every invariant holds (single-version) |
| `safe_undo_mvcc`, `safe_redo_mvcc` | - | every invariant holds (MVCC) |
| `bad_unvalidated_{undo,redo}` | `ValidatedRead`: read the home directly | `NoTornRead` |
| `bad_no_recheck_{undo,redo}` | `Recheck`: consult the store, no generation re-check | `NoTornRead` |
| `bad_read_pending_undo` | `SkipPending`: a pending head counts as visible | `NoTornRead` (reads the home being written) |
| `bad_read_pending_redo` | same | `ReadsCommitted` (returns the uncommitted image) |
| `bad_register_after_write` | `RegisterFirst`: Undo writes the homes, then registers | `NoTornRead` |
| `bad_version_after_read_{undo,redo}` | `VersionFirst`: the CC version is recorded after the bytes | `Serializable` |
| `bad_bump_after_release_{undo,redo}` | `BumpBeforeRelease`: latch released before the version bump | `Serializable` |
| `bad_no_write_latch_{undo,redo}` | `WriteLatch`: writers latch their writes shared | `Serializable` (lost update) |
| `bad_no_write_latch_undo_mvcc` | same, MVCC | `NoTornRead` (two writers on one home) |
| `bad_no_write_latch_redo_mvcc` | same, MVCC | `Serializable` |
| `bad_no_write_latch_{undo,redo}_mvcc_r10` | same, only `StampOrder` checked | `StampOrder` (R10) |
| `bad_install_ungated_redo_mvcc` | `InstallGate`: installs ignore snapshots | `ReadsCommitted` (an old snapshot finds no version) |
| `witness_retry_{undo,redo}` | - | `NoRetry` violated: a validated read retries |
| `witness_pending_bypass_undo` | - | `NoPendingBypass` violated: a read is answered from the pre-image while a writer is pending |
| `witness_undo_failure` | - | `NoUndoFailure` violated: an Undo writer fails after writing a home |
| `witness_mvcc_two_commits_{undo,redo}` | - | `NoTwoCommits` violated: two MVCC commits happen (both writers can commit) |
| `witness_mvcc_old_snapshot_read_{undo,redo}` | - | `NoOldSnapshotRead` violated: a snapshot read returns a version older than the newest committed one |
| `witness_redo_mvcc_install` | - | `NoHomeWrite` violated: a Redo + MVCC install happens |

The distinct-state counts are in `evidence/checks.json`. The MVCC cases are small (a few
thousand states) because a snapshot read is one step; the witnesses show that their
interesting states (two commits, old snapshot reads, delayed installs) are reached.

## Abstractions and non-claims

- One read per object per transaction; reads of a transaction's own writes come from its
  staged payloads in the code and are not modelled.
- Crashes and recovery are not modelled: the mechanism changes no durable state and no order
  relative to the commit point (`inplace_version_store/InPlaceVersions.tla` covers recovery).
- GC pins are not modelled (`InPlaceVersions.tla`, `InPlaceMvccRedo.tla`); the Redo install
  here may run at any time after the commit point, which includes the delays a pin causes.
- The 64-way sharding is reduced to one generation per object: the code's generation is per
  shard, so a retry also happens on a mutation of another object in the same shard (more
  retries, never fewer).
- The latch's internals (sharded, ordered acquisition) are `certification_shards`; it is one
  atomic step here.
- Liveness is not checked (deadlock checking is off: a finished run has no enabled action).
