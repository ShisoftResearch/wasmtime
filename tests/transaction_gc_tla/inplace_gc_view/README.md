# GC marker reading E versions through the in-place version store

Model of design section 4: the collector captures E, pins it, marks the
graph reading each object's E version from the store while in-place commits run,
then finalizes exclusively with `Keep(F) = Marked(E) u PostE`.

- Objects `o1..o4`; `o1` is the root. Initial heap `o1 -> o2 -> o3`, `o4` unallocated.
  `Commit(o, S, fresh)` atomically rewrites the references of a reachable object
  `o` to `S` (reachable objects plus optionally one freshly allocated object, which
  is born after E). In-place commits do not change an object's record version, so
  PostE is exactly the objects born after E.
- `Scheme = "Undo"`: a commit registers the pre-image then overwrites the home;
  `Retire` drops a pre-image no pin needs. `Scheme = "Redo"`: a commit adds an
  uninstalled image; `Install` writes the oldest image to the home only if the pin
  predicate allows (no E pin sits in the interval of the home version).
- `ReadAt(o, E)`: newest retained version with stamp `<= E`, falling back to the home.
  Marker: `Capture` (pin E, gray = {root}), `Scan(o)` (read E version, mark and
  gray its referents), `MarkDone` (marking complete, the marks of E are durable;
  closing follows and commits may interleave), `Finalize` (exclusive, atomic:
  reclaim `exists \ Keep`, release the pin).
- `Crash` discards the RAM store. During marking it abandons the cycle; the next
  `Capture` recaptures a fresh E. During closing (E complete, before the F seal) the
  durable marks survive and closing resumes without the store and without a pin,
  because closing reads record versions only (code: step 4, `state.rs` recovery).
  `Recover` replays the newest committed Redo image.

## Invariants

`NoLiveReclaimed` (nothing reachable at F is reclaimed), `EViewConsistent` (each
marker read equals the committed value as of E), `StoreLatestCorrect`,
`EViewAvailable` (while pinned the store reproduces the E version of every
object that existed at E), `NoInstallWhileEPinned` (Redo), `NoDropWhileEPinned`
(Undo), `MarkingHoldsPin`, `TypeOK`.

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: 4 objects, `MaxCommits = 2`, `MaxCrashes = 1`, `MaxCycles = 2`
(three commits gave more than 21M distinct states without finishing; two commits
suffice for the lost-object race and for crash plus recapture).

| Case | Expected | Distinct states |
| --- | --- | --- |
| `safe_undo` | all invariants hold | 1,322,387 |
| `safe_redo` | all invariants hold | 1,387,464 |
| `bad_marker_reads_home` (Undo) | violates `NoLiveReclaimed` (lost-object race) | - |
| `bad_redo_marker_reads_home` (Redo, marker reads the home instead of the store) | violates `EViewConsistent`: design flaw, see below | - |
| `bad_no_gc_pin` | violates `EViewConsistent` | - |
| `bad_pin_release_early` (pin released while the marker still has gray objects) | violates `EViewConsistent` | - |
| `bad_no_poste` | violates `NoLiveReclaimed` | - |
| `bad_resume_after_crash` (cycle resumed over changed homes) | violates `NoLiveReclaimed` | - |
| `bad_redo_install_ignores_pin` | violates `EViewConsistent` | - |
| `witness_updated_traced_undo` / `_redo` | `NoUpdatedTraced` violated: an object updated in place during the cycle is traced from its E version | - |
| `witness_resumed_closing_undo` / `_redo` | `NoResumedClosing` violated: a crash after E marking completed is followed by resumed closing (no pin, empty store) | - |

## Abstractions and non-claims

- A commit (pre-image or after-image registration, home write, publish) is one atomic
  step; tearing and the seqlock are covered by `../inplace_version_store`.
- Only the E pin exists here (no MVCC snapshots); mutators only reference reachable
  objects, so garbage never becomes reachable.
- The marker is a single worklist; parallel marking, copying/compaction and
  the cut/handoff protocol are not modelled. "Pin released before finalize" is modelled as
  releasing the pin before marking completes; the safe protocol releases it in `Finalize`
  and on crash.
- Finalize reclaims by `exists \ Keep`; the durable replacement authority is abstracted.

## Finding: the Redo marker cannot read the home directly

Design 4.1 says that under Redo, because installs of E-existing objects are blocked
while the E pin is held, "the home *is* the E version" and the marker may read the
home. That holds only for images committed after E. An image committed before E
but not yet installed (installation is lazy, or held back by an MVCC snapshot) is
part of the E version and is not in the home when the pin is taken. Case
`bad_redo_marker_reads_home` finds it in four steps: commit, capture, scan. The
safe cases read through `ReadAt(o, E)`, which returns the uninstalled image.
The marker must therefore always go through the store (`read_bytes(id, E)`) in Redo too,
or capture must first install every pre-E image, which an MVCC pin can prevent.
