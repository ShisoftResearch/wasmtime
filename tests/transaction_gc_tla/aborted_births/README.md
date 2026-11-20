# Aborted promotions on persistent-offset addressing (rule B)

Model of the re-promotion fix in `docs/shisoft/2026-11-20-inplace-offset-design.md`
(Phase 3b notes, option B; Phase 3c notes): under MVCC on offsets a commit can
fail after it made a promoted object's birth record durable and abort
in-process. Before rule B the direct-chain registry kept that aborted birth as
the object's tail, a second promotion of the same object wrote another durable
birth and was refused, and recovery then found two roots of one object
("forked chain: multiple physical roots for one object").

Rule B: **an aborted birth is garbage, not history.**

1. *In-process.* The in-process abort of a publication forgets every birth of
   it from the registry (a member with rank 1 whose object has no other
   member). A re-promotion of the object is a new root (rank 1).
2. *Recovery.* A current chain member that is not committed, has a null
   predecessor and has no successor is an orphan birth and is not part of the
   recovered topology (its publication loses the member; a publication left
   without members is dropped). This holds whether or not its object has
   another root: an object whose **only** root is an aborted birth is not
   recovered either. Before rule B recovery kept such a lonely orphan as the
   object's registered tail; since the allocation frontier counts committed
   records only, the object's id is allocated again after the reopen, and its
   first promotion was then refused exactly as in the in-process case
   (`bad_lonely_orphan_kept_*`).
3. *GC.* The next capture selects the registry's members only, so the seal's
   retirement frees an orphan's body.

A committed member is never dropped: it is a root only if it is the first
committed record of its object, and an uncommitted member with a successor is
kept (no rule-B path creates one).

## State and actions

One object X, promoted in place (it keeps its id across attempts), and one
durable parent P whose field names X's record.

- Durable: `rec[i]` (birth body `R_i` present), `lp[i]` (attempt `i`'s commit
  point), `home` (Undo/Redo: the record P's home names), `undoImg`, `redoImg`.
- RAM: `cur`/`phase` (the attempt in flight), `outcome`, `reg` (X's members in
  the registry), `xVol` (X is a promotable volatile object; after a crash, its
  id is allocatable again unless X committed), `quarantined`, `pin`.

| Action | Code |
|---|---|
| `Begin`, `Publish` | an attempt starts; `R_i` (Zero: and P's new version) is durable |
| `Register` | `install_direct_chain_members`: a birth names no predecessor, so it is refused (quarantine) when X already has a member |
| `FailUnregistered` | a failure between publication and registration: outcome unknown, quarantine |
| `Write` | Undo: before-image, then the home in place; Redo: after-image; Zero: nothing more |
| `Lp`, `Finish` | commit point; Undo retires its image, Redo installs |
| `Fail` | MVCC terminal commit aborts in-process before the commit point: Undo restores the home, Redo drops the image, rule B forgets the birth |
| `Crash` | RAM lost, every step (recovery included) |
| `RecoverRepair`, `RecoverInstall` | durable image repair, then the RAM topology with rule B (a crash may fall between them) |
| `Reclaim` | a GC cycle with no commit in flight: retires every body outside the registry |
| `PinBegin`, `PinRead`, `PinEnd` | a snapshot reads P's field at its stamp, then the X record it names |

## Invariants

`RecoveryNeverFails`, `NoRefusal` (no re-promotion is refused),
`CommittedNeverDropped` (a committed record keeps its body, is registered when
running, and is never dropped by recovery), `CurrentReadCorrect` (P's committed
field resolves; Undo/Redo homes agree with no commit in flight),
`RegistryHoldsNoAbortedBirth`, `SnapshotNeverReadsAborted` (a snapshot read
resolves a present, committed record born at or before it), `TypeOK`.

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: `MaxAttempts = 4`, `MaxCrashes = 3`, `MaxGcs = 2`, `MaxPins = 2`;
each case for `Zero`, `Undo` and `Redo`. Exhaustive, no symmetry, no depth
bound. The safe cases have 86,596 (Zero) and 90,034 (Undo, Redo) distinct
states.

| Case | Bug flags | Expected |
|---|---|---|
| `safe_*` | none | every invariant holds |
| `bad_keep_aborted_tail_*` | the abort keeps the birth in the registry | `NoRefusal` |
| `bad_recovery_keeps_orphans_*` | recovery keeps uncommitted roots | `RecoveryNeverFails` |
| `bad_lonely_orphan_kept_*` | same, checked for the lonely orphan | `RegistryHoldsNoAbortedBirth` |
| `bad_pre_b_*` | both of the above (the code before rule B) | `RecoveryNeverFails` (the probe's failure) |
| `bad_drop_lonely_roots_*` | recovery drops every root without a successor | `CommittedNeverDropped` |
| `bad_read_registry_tail_*` | a reader resolves X through the registry tail | `SnapshotNeverReadsAborted` |
| `witness_repromote_commit_*` | none | `NoRepromoteCommit` violated: a re-promotion commits after an aborted durable birth |
| `witness_orphan_reclaim_*` | none | `NoOrphanReclaim` violated: GC retires an orphan's body |
| `witness_commit_after_drop_*` | none | `NoCommitAfterDrop` violated: recovery drops an orphan and a later promotion of the same id commits |
| `witness_lonely_orphan_dropped_*` | none | `NoLonelyOrphanDropped` violated: recovery drops the only root of an object |

## Non-claims

- One object, one Store, one writer; P's own version chain and the version
  store are abstract (`../inplace_offset_homes` checks them).
- The in-process forget is atomic with the abort. In the code it runs in
  `abort_direct_chain_outcome` (the `abort_outcome` hook) while the commit
  still holds its commit admission, so no GC capture (which needs no commit
  in flight) falls between them.
- Births only: rule B does not touch an aborted member with a predecessor
  (an aborted version of an existing object stays as routing history).
