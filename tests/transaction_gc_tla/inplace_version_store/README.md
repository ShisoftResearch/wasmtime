# In-place version store (Undo pre-images, Redo delayed install)

Model of `HomeVersionStore` from the in-place MVCC/GC design
(`inplace-mvcc-gc-design.md`, sections 2.1-2.6 and 3). One mechanism serves both
schemes: a per-object chain, newest first, of entries `(commit stamp, body)` where
the body is either the marker `InHome` or the bytes of that version.

- **Undo** (`Scheme = "Undo"`): the home holds the newest version. `Prepare`
  logs the undo image durably, registers a pending head entry and turns the
  previous head into a `Bytes` pre-image; then `HomeBegin`/`HomeEnd` overwrite
  the home (the home is `TORN` in between); `Publish` stamps the head;
  `Drop` retires a pre-image.
- **Redo**: `Prepare` registers a pending `Bytes(after)` entry above the base
  (`InHome`) entry; `Publish` stamps it and makes the image durable;
  `Install` writes the home and flips the entry to `InHome` atomically
  and retires the redo images it covers. Installation is lazy (any time the gate holds).
- **One pin predicate** (`Needed`, `InstallOk`): an entry is retained iff it is the
  newest committed entry (current readers, abort restore; a pending newer entry
  counts as +infinity) or some pin `p` lies in `[stamp, stamp of next newer entry)`.
  Redo installs version `v` iff every pin is `>= stamp(v)`. Pins are the MVCC
  snapshot readers and the GC E pin (reader class `GcReaders`).
- **Readers** (`SnapReaders` pinned at their snapshot, `GcReaders` pinned as the E
  stamp, `CurReaders` unpinned, reading the newest committed state). A read is
  the design's 2.4 protocol: if the object has no entry, probe `gen[o]`, read the
  home, re-check `gen[o]` (seqlock; retry on mismatch); otherwise one atomic
  step under the shard lock (`read_visible`, then home bytes if the entry is `InHome`).
- `Abort` restores the home from the undo image, then pops the pending head and
  re-marks the previous entry `InHome` (Undo); drops the pending head (Redo).
- `Crash` discards all RAM (chains, pins, readers, in-flight writers);
  `Recover` rolls back an uncommitted undo image (Undo) or replays the newest
  committed redo image per object (Redo).

## What it checks

| Invariant | Meaning |
| --- | --- |
| `SnapshotReadsCorrect` | a snapshot/GC read returns exactly the committed value as of its pin |
| `CurrentReadsCorrect` | a current read returns a committed value between the newest value at its start and at its end (never `TORN`, never uncommitted) |
| `NoDropWhileNeeded` | for every pin and object, the entry for the version at the pin is still in the chain (or the home, if the chain is empty) |
| `NoInstallWhileNeeded` | Redo: the home never runs ahead of any pin |
| `RecoveryCommitted` | right after `Recover`, every home equals the last committed value |
| `InHomeEntryMatchesHome`, `QuiescentHome`, `TypeOK` | the `InHome` entry describes the home bytes; with no chain and no writer the home is the last committed value |

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: one object `o1`, readers `s1` (snapshot), `g1` (GC pin), `c1` (current),
`MaxCommits = 3`, `MaxAborts = 1`, `MaxCrashes = 1`, `MaxBegins = 2`
(two objects gave more than 18M distinct states and was not exhausted; objects
are independent apart from the global stamp, which the single object already
exercises with 3 commits).

| Case | Expected | Distinct states |
| --- | --- | --- |
| `safe_undo` | all invariants hold | 626,335 |
| `safe_redo` | all invariants hold | 109,465 |
| `bad_drop_early` (Undo drops the pre-image ignoring pins) | violates `NoDropWhileNeeded` | - |
| `bad_install_early` (Redo installs ignoring pins) | violates `NoInstallWhileNeeded` | - |
| `bad_read_home_old` (old snapshot reads the home) | violates `SnapshotReadsCorrect` | - |
| `bad_late_register` (Undo registers the entry after the home write; the seqlock then sees an unchanged generation) | violates `CurrentReadsCorrect` | - |
| `bad_redo_flip_nonatomic` (chain head flipped before the home write) | violates `CurrentReadsCorrect` | - |
| `bad_recover_older` (Redo recovery replays the oldest unretired image) | violates `RecoveryCommitted` | - |
| `bad_abort_leaves_entry` (Redo abort leaves its entry published) | violates `SnapshotReadsCorrect` | - |
| `bad_ignore_gc_pin_undo` / `_redo` (retirement/install looks at snapshots only) | violate `NoDropWhileNeeded` / `NoInstallWhileNeeded` | - |
| `witness_old_read_from_store_undo` / `_redo` | `NoOldStoreRead` violated: an old snapshot is served from a `Bytes` entry | - |
| `witness_redo_late_install` | `NoLateInstall` violated: an install that was blocked at publish happens after the pins advanced | - |
| `witness_redo_replay`, `witness_undo_rollback` | recovery replays an image / rolls back an undo image | - |

## Abstractions and non-claims

- Values are transaction ids, stamps are commit ordinals; one object per transaction
  (writers of one object are serialised by its lock, so ids increase with stamps).
- RAM-chain bodies and homes are single values; no byte-level tearing beyond the
  `TORN` marker of the Undo overwrite. A Redo install is one atomic step
  (shard write lock held across the home write, design 2.3); its torn crash
  window is repaired by replay.
- Pins only start at the current clock (snapshots begin at `visible_timestamp`),
  and a pending commit is +infinity for the retention rule.
- Logging is reduced to the undo image (Undo) and committed redo images retired
  when installed or superseded. Chunk-group accounting (`InstallGroup`), the
  64-way sharding, back-pressure and the install-policy knob are not modelled.
- Certification, multi-object transactions and linear-memory granules are out of scope.

## Mapping to the design

`Prepare`/`Register` -> `register_pre_image` / `register_after_image` (2.5);
`Publish` -> commit LP; `Drop`/`Install` -> `advance_object` / `try_install`;
`ReadStart`/`ReadHome`/`ReadCheck` -> `HomeVersionStore::read` (2.4);
`Needed`, `InstallOk` -> `state_before_needed`; `Recover` -> `undo_recovery.rs`.
