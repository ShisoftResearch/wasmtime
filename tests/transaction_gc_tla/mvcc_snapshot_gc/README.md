# Persistent GC beside MVCC snapshots and pending commits (step 7)

Model of the step-7 rules in `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`
("Step 7 rules"): which steps of a persistent GC cycle may run while MVCC
snapshots are open and commits are pending, and what reclamation must wait for.
Before step 7 every GC call needed no open snapshot and no pending commit (the
MVCC GC barrier), so a workload that always has a snapshot open starved the
collector; control `bad_old_barrier_live` shows that starvation.

- Objects `o1..o4`; `o1` is the root. Initial heap `o1 -> o2 -> o3`, `o4`
  unallocated. `hist[o]` is every version of `o` with its commit stamp.
- Readers `r1, r2` hold MVCC snapshots: `Begin(r)` takes the visible stamp,
  `End(r)` finishes it and prunes the RAM history (`ram`) no remaining pin needs
  (the open snapshots, and the GC E pin of an in-place cycle).
- A writer is a reader with an open snapshot. `Durable(r, o, S, fresh)` is
  certification plus the durable commit point: `o` gets references `S`
  (optionally to one freshly allocated object); the version is durable but not
  yet visible. `Stamp` publishes it (the MVCC stamp). One commit is pending at a
  time; the committer's snapshot stays registered until `Stamp` (as in the code,
  which finishes the workspace snapshot after the commit).
  Certification is serializable (the code validates every read and write
  granule against the snapshot): a referent counts only if it was reached
  through objects with no version after the snapshot.
- `Scheme = "Zero"`: the marker reads the E inventory (durable records at the cut,
  `Edur`). `"Undo"`/`"Redo"`: the marker reads in-place homes through the version
  store at the E stamp (`E`, the visible stamp); the store itself is abstracted as
  correct (it is checked by `../inplace_version_store` and `../inplace_gc_view`).
  `"Redo"` adds uninstalled images (`uninst`) and `Install(o)`, enabled when every
  pin is at or above the image's stamp.
- Collector: `Capture` (E = visible stamp, Edur = durable stamp, birth frontier,
  E pin for in-place), `Scan(o)` (a marking slice), `MarkDone`, `Finalize`
  (closing, F seal and handoff: `Keep(F) = Marked(E) u PostE`, the reclaim set is
  fixed, the E pin ends), `Reclaim` (the reclaim set becomes unreadable). PostE:
  allocated after the frontier, or absent from the E inventory, or (Zero) a new
  record version after E.
- `Rebase` is the full MVCC rebase: it validates that every object with MVCC
  history (`chains`) still exists, then drops all history but the newest version.
  It needs no open snapshot, no pending commit and no E pin.
- `Crash` drops every snapshot and all RAM history; recovery commits the durable
  pending commit and replays Redo images. Marking is abandoned; a sealed F resumes.

## Rules (each has a negative control)

| Rule | Action guard | Control | Violates |
| --- | --- | --- | --- |
| R1 marking, closing, F seal and handoff run beside snapshots and pending commits | `Scan`, `MarkDone`, `Finalize` have no snapshot or commit condition | (positive: `safe_*`, witnesses) | - |
| R2 an E cut needs no pending commit | `Capture`: `~pend.on` | `bad_capture_pending_zero`, `_undo`, `_redo` | `NoLiveReclaimed`, `NoLiveReclaimed`, `MarkerReadsCut` |
| R3 reclamation waits for no snapshot older than E | `Reclaim`: every open snapshot `>= E` | `bad_reclaim_ignores_snapshots`, `_undo` | `SnapshotSafe` |
| R4 reclaimed objects take their MVCC history with them | `Reclaim` drops `chains`/`ram` of the reclaimed set | `bad_keep_collected_history` | `RebaseValid` |
| R5 no full rebase beside an open snapshot (or a pending commit, or the E pin) | `Rebase` guard | `bad_rebase_with_snapshots` | `SnapshotReadable` |
| R6 Redo: no reclaimed object keeps an uninstalled image | `Reclaim`: `uninst[o] = {}` for the reclaim set | `bad_reclaim_uninstalled_redo` | `NoInstallIntoReclaimed` |
| R7 (relied on) certification validates reads, not only writes | `Durable` uses `ReachStable` | `bad_no_read_validation`, `_undo` | `NoLiveReclaimed` |
| Progress: a cycle that starts marking completes, with snapshots overlapping forever | (R1-R3; fairness: every snapshot ends, every commit is stamped) | `bad_old_barrier_live` (every GC step needs no snapshot and no pending commit) | `Progress` |

R2 is needed for out-of-place records too: with a commit past its commit point
but not stamped, the inventory holds the new version while E (and every snapshot
at E, which passes R3) still sees the old one, so a snapshot at E reaches objects
the E inventory has already unlinked (`bad_capture_pending_zero`). For
in-place homes the marker's E reads miss the commit while its fresh object is in
the E inventory below the frontier (`bad_capture_pending_undo`).

R3 is sufficient because of R7: a snapshot at or after E reaches only objects that
were reachable at E or are born after it; with read validation a transaction whose
snapshot is older than E cannot commit a reference to an object that is garbage at
E (it reached it through an object some commit changed before E). Without it the
old snapshot's commit resurrects the object after the reclaim set is fixed.

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: 4 objects, 2 readers, `MaxCycles = 1`. Safety: `MaxCommits = 2`,
`MaxCrashes = 1` for the safe cases, 0 for the controls. Liveness: `MaxCommits = 1`,
no crash. TLC 2.19, `-workers auto`, local (Java 25); the whole suite takes about 12 minutes on 32 threads.
Counterexample lengths are those of these runs: with several workers TLC does not
guarantee the shortest trace.

| Case | Expected | Distinct states | Counterexample (states) |
| --- | --- | ---: | ---: |
| `safe_zero` | all invariants hold | 11,013,405 | - |
| `safe_undo` | all invariants hold | 10,088,173 | - |
| `safe_redo` | all invariants hold | 21,885,513 | - |
| `live_zero` | `Progress` holds | 30,108 | - |
| `live_redo` | `Progress` holds | 41,180 | - |
| `bad_capture_pending_zero` | `NoLiveReclaimed` | - | 8 |
| `bad_capture_pending_undo` | `NoLiveReclaimed` | - | 10 |
| `bad_capture_pending_redo` | `MarkerReadsCut` | - | 5 |
| `bad_reclaim_ignores_snapshots` (Zero) | `SnapshotSafe` | - | 9 |
| `bad_reclaim_ignores_snapshots_undo` | `SnapshotSafe` | - | 9 |
| `bad_keep_collected_history` (Zero) | `RebaseValid` | - | 11 |
| `bad_rebase_with_snapshots` (Zero) | `SnapshotReadable` | - | 5 |
| `bad_reclaim_uninstalled_redo` | `NoInstallIntoReclaimed` | - | 13 |
| `bad_no_read_validation` (Zero) | `NoLiveReclaimed` | - | 13 |
| `bad_no_read_validation_undo` | `NoLiveReclaimed` | - | 13 |
| `bad_old_barrier_live` (Zero) | `Progress` violated (lasso of overlapping snapshots) | - | 13 |
| `witness_scan_old_snapshot` (Undo) | `NoScanWithOldSnapshot` violated: a slice ran beside a snapshot older than E | - | 6 |
| `witness_scan_pending` (Redo) | `NoScanWithPending` violated: a slice ran beside a pending commit | - | 5 |
| `witness_reclaim_with_snapshot` (Zero) | `NoReclaimWithSnapshot` violated: reclamation ran with a snapshot open | - | 11 |

Invariants: `NoLiveReclaimed` (nothing reachable in the visible or durable state is
reclaimed), `SnapshotSafe` (nothing an open snapshot reaches is reclaimed),
`SnapshotReadable` (every version an open snapshot reads is retained),
`MarkerReadsCut` (each marker read is the version the E inventory stands for),
`RebaseValid`, `NoInstallIntoReclaimed`, `TypeOK`.

## Abstractions and non-claims

- One GC call is not modelled: each collector action is one step, and the
  trace admission's exclusion of new commit registrations for the length of a
  call is not needed by the model (it allows `Durable` between any two steps).
  In the code commits are additionally excluded from GC calls by the region's
  user permit.
- Moving collection (in-place compaction, the copying cleaner's moves) and the
  E-view machinery are not modelled: compaction keeps the full barrier in the
  code (it moves homes the version store names and needs the store drained, which
  needs the rebase). Copying under Zero moves records whose MVCC history is in RAM.
- Offset addressing (snapshot history in superseded physical records) is not
  modelled; the code makes every reclaiming step wait for the full barrier there.
- The version store is abstracted as correct; R6 abstracts "service the
  installs, then reclaim" (the code installs every image the pins allow before the
  first reclaiming step; the reclaimed objects' images all qualify by R3).
- Snapshots are a set of stamps per reader (two readers); a snapshot only begins at
  the visible stamp.
