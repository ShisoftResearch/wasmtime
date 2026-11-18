----------------------------- MODULE InPlaceHome -----------------------------
(* Moving an in-place object home (Undo logging) during persistent GC.

   An in-place home is one durable record. A transaction writes it in place
   after logging an undo image of the old record; its commit makes that image
   no longer required. In-place writes never change the record's version
   (the object header must stay as it is). Compaction of a mixed chunk copies
   the home to a new chunk at a higher record version, publishes the copy with
   an LP, installs it in the object directory, and retires the old chunk.

   Recovery selects the highest-version committed record that is not retired
   (the winner) and repairs it from a pending undo image. Pending images stay
   in the log after a repair, so a later recovery sees them again.

   The runtime runs the whole move inside one GC call under exclusive
   admission (one attached Store, no user commit, no active transaction), so
   no writer holds a lock across it. A writer that locks later reads its home
   from the directory (`acquire_object_write`). Recovery skips a pending image
   taken from an older record than the winner (`repair_object_homes`).

   Controls:
   - NoGuard: GC steps interleave with a writer that holds a lock.
   - StaleSlot: a writer keeps the home it cached before the move.
   - SkipSuperseded = FALSE: recovery applies a superseded image to the copy,
     which the home's header check refuses. *)
EXTENDS Integers

CONSTANTS MaxWrites, MaxCrashes,
          Guard,          \* GC only while no writer holds a lock
          Refresh,        \* a writer reads its home from the directory when it locks
          SkipSuperseded  \* recovery ignores images older than the winner

Locs == {"old", "new"}
None == -1                \* no record / no image (values are 0..MaxWrites)

VARIABLES val, ver, lp, retired, dir, lock, wrote, cached, image, gc,
          acked, writes, crashes, stuck
vars == <<val, ver, lp, retired, dir, lock, wrote, cached, image, gc,
          acked, writes, crashes, stuck>>

NoImage == [v |-> None, ver |-> None]

Init ==
    /\ val = [l \in Locs |-> IF l = "old" THEN 0 ELSE None]
    /\ ver = [l \in Locs |-> IF l = "old" THEN 1 ELSE 0]
    /\ lp = [l \in Locs |-> l = "old"]
    /\ retired = {}
    /\ dir = "old"
    /\ lock = "unlocked"
    /\ wrote = FALSE
    /\ cached = "old"
    /\ image = NoImage
    /\ gc = "idle"
    /\ acked = 0
    /\ writes = 0
    /\ crashes = 0
    /\ stuck = FALSE

LiveIn(v) == {l \in Locs : lp[l] /\ l \notin retired /\ v[l] # None}
WinnerIn(v) == CHOOSE l \in LiveIn(v) : \A m \in LiveIn(v) : ver[l] >= ver[m]
Winner == WinnerIn(val)

GcRunning == gc \in {"copied", "published"}

\* --- Writer: lock, write in place (undo image first), commit. ---
Lock ==
    /\ lock = "unlocked" /\ writes < MaxWrites /\ ~stuck
    /\ (Guard => ~GcRunning)
    /\ lock' = IF Refresh THEN dir ELSE cached
    /\ cached' = lock'
    /\ UNCHANGED <<val, ver, lp, retired, dir, wrote, image, gc, acked,
                   writes, crashes, stuck>>

Write ==
    /\ lock # "unlocked" /\ ~wrote
    /\ LET l == lock IN
       IF l \in retired
         THEN UNCHANGED <<val, image>>            \* bytes land in a freed chunk
         ELSE /\ image' = [v |-> val[l], ver |-> ver[l]]
              /\ val' = [val EXCEPT ![l] = writes + 1]
    /\ wrote' = TRUE
    /\ UNCHANGED <<ver, lp, retired, dir, lock, cached, gc, acked, writes,
                   crashes, stuck>>

\* The commit point: this and every older image of the object stop being
\* required (a later committed image supersedes them, `is_required`).
Commit ==
    /\ wrote
    /\ acked' = writes + 1
    /\ writes' = writes + 1
    /\ image' = NoImage
    /\ lock' = "unlocked"
    /\ wrote' = FALSE
    /\ UNCHANGED <<val, ver, lp, retired, dir, cached, gc, crashes, stuck>>

\* --- GC: copy, LP + directory install, retire the old chunk. ---
Copy ==
    /\ gc = "idle" /\ dir = "old" /\ ~stuck
    /\ (Guard => lock = "unlocked")
    /\ val' = [val EXCEPT !["new"] = val["old"]]
    /\ ver' = [ver EXCEPT !["new"] = ver["old"] + 1]
    /\ gc' = "copied"
    /\ UNCHANGED <<lp, retired, dir, lock, wrote, cached, image, acked, writes,
                   crashes, stuck>>

Publish ==
    /\ gc = "copied"
    /\ (Guard => lock = "unlocked")
    /\ lp' = [lp EXCEPT !["new"] = TRUE]
    /\ dir' = "new"
    /\ gc' = "published"
    /\ UNCHANGED <<val, ver, retired, lock, wrote, cached, image, acked, writes,
                   crashes, stuck>>

Retire ==
    /\ gc = "published"
    /\ (Guard => lock = "unlocked")
    /\ retired' = {"old"}
    /\ val' = [val EXCEPT !["old"] = None]
    /\ gc' = "done"
    /\ UNCHANGED <<ver, lp, dir, lock, wrote, cached, image, acked, writes,
                   crashes, stuck>>

\* A crash loses the lock and an unpublished copy. Recovery selects the
\* winner, repairs it from a pending image of the same version, and installs
\* it in the directory. A published move whose retirement was cut finishes on
\* the next collection (deferred retirement).
Crash ==
    /\ crashes < MaxCrashes /\ ~stuck
    /\ LET unpublished == gc = "copied"
           v1 == IF unpublished THEN [val EXCEPT !["new"] = None] ELSE val
           w == WinnerIn(v1)
           pending == image.v # None
           same == pending /\ image.ver = ver[w]
           superseded == pending /\ image.ver < ver[w]
       IN /\ val' = IF same THEN [v1 EXCEPT ![w] = image.v] ELSE v1
          /\ stuck' = (superseded /\ ~SkipSuperseded)  \* header check refuses
          /\ dir' = w
          /\ cached' = w
          /\ gc' = IF unpublished THEN "idle" ELSE gc
    /\ lock' = "unlocked"
    /\ wrote' = FALSE
    /\ crashes' = crashes + 1
    /\ UNCHANGED <<ver, lp, retired, image, acked, writes>>

\* Terminal: every write and crash spent (or recovery refused), nothing in flight.
Done ==
    /\ lock = "unlocked"
    /\ (stuck \/ (writes = MaxWrites /\ crashes = MaxCrashes))
    /\ UNCHANGED vars

Next == Lock \/ Write \/ Commit \/ Copy \/ Publish \/ Retire \/ Crash \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ dir \in Locs /\ gc \in {"idle", "copied", "published", "done"}
    /\ LiveIn(val) # {}
    /\ image.v = None \/ image.ver <= ver[Winner]

\* With no transaction in flight, the winner holds the last acknowledged value.
NoLostUpdate == wrote \/ val[Winner] = acked
\* The runtime directory agrees with what recovery would select.
DirectoryIsWinner == dir = Winner
\* Recovery never meets an image it must apply but cannot.
RecoveryApplies == ~stuck
\* Witness: a write commits at the new home after the move.
NoWriteAfterMove == ~(gc = "done" /\ acked > 0 /\ val["new"] = acked /\ ~wrote
                       /\ dir = "new" /\ writes > 0 /\ image = NoImage
                       /\ crashes = 0)
=============================================================================
