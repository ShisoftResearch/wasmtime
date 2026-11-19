---------------------------- MODULE MvccSnapshotGc ----------------------------
(* Step 7: a persistent GC cycle that runs while MVCC snapshots are open and
   commits are pending.  Which GC steps may run with an open snapshot, and
   what must reclamation wait for?  See README.md. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Scheme, Objs, Readers, MaxCommits, MaxCycles, MaxCrashes,
          BugCapturePending, BugReclaimIgnoresSnapshots, BugKeepCollectedHistory,
          BugRebaseWithSnapshots, BugReclaimUninstalled, BugNoReadValidation,
          BugOldBarrier

ASSUME Scheme \in {"Zero", "Undo", "Redo"}

InPlace == Scheme # "Zero"
Root == "o1"
NONE == "none"
NOSNAP == 99            \* a reader with no open snapshot
NoPend == [on |-> FALSE, r |-> "none", o |-> "none", fresh |-> "none", t |-> 0]

VARIABLES clock, cr, up, cycles,
          hist, pend, exists, everUsed, reclaimed, allocN, allocAt,   \* heap + commits
          snap,                                                       \* MVCC snapshots
          ram, chains, uninst,                                        \* RAM history, store
          gcPhase, E, Edur, frontier, pinned, marked, gray, toReclaim,
          badCut, rebaseBroken, installReclaimed,                     \* safety flags
          scanOld, scanPending, reclaimWithSnap                       \* witness flags

vars == <<clock, cr, up, cycles, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
          snap, ram, chains, uninst, gcPhase, E, Edur, frontier, pinned, marked, gray,
          toReclaim, badCut, rebaseBroken, installReclaimed, scanOld, scanPending,
          reclaimWithSnap>>

\* ---------------------------------------------------------------- helpers
Max(S) == CHOOSE x \in S : \A y \in S : y <= x
Min(S) == CHOOSE x \in S : \A y \in S : x <= y
\* hist[o]: every version with its stamp, the durable-but-unstamped one of the
\* pending commit included (stamp clock + 1).
Idx(o, s) == {i \in 1..Len(hist[o]) : hist[o][i].st <= s}
TruthAt(o, s) == IF Idx(o, s) = {} THEN {} ELSE hist[o][Max(Idx(o, s))].v
TruthSt(o, s) == IF Idx(o, s) = {} THEN NOSNAP ELSE hist[o][Max(Idx(o, s))].st
BornBy(o, s) == Idx(o, s) # {}
LastSt(o) == IF hist[o] = <<>> THEN NOSNAP ELSE hist[o][Len(hist[o])].st
\* Durable state: the pending commit has passed its commit point.
MaxSt == IF ~pend.on THEN clock ELSE clock + 1

RECURSIVE Iter(_, _, _)
Iter(S, s, n) == IF n = 0 THEN S ELSE Iter(S \cup UNION {TruthAt(x, s) : x \in S}, s, n - 1)
ReachAt(s) == Iter({Root}, s, Cardinality(Objs))

\* Serializable certification (all reads and writes validated at the commit):
\* a referent counts only if the transaction reached it through objects that
\* have no version after its snapshot.
Stable(o, s) == LastSt(o) <= s
RECURSIVE IterStable(_, _, _)
IterStable(S, s, n) ==
  IF n = 0 THEN S
  ELSE IterStable(S \cup UNION {TruthAt(x, s) : x \in {y \in S : Stable(y, s)}}, s, n - 1)
ReachStable(s) == IterStable({Root}, s, Cardinality(Objs))

OpenSnaps == {snap[r] : r \in {x \in Readers : snap[x] # NOSNAP}}
Quiet == OpenSnaps = {} /\ ~pend.on
\* The pins of RAM history: open snapshots, and the GC E pin of an in-place cycle.
Pins == OpenSnaps \cup (IF pinned THEN {E} ELSE {})
LastStamped(o) == TruthSt(o, clock)
Prune(o, pins) == ram[o] \cap ({TruthSt(o, p) : p \in pins} \cup {LastStamped(o)})

\* ---------------------------------------------------------------- init
Init ==
  /\ clock = 0 /\ cr = 0 /\ up = TRUE /\ cycles = 0
  /\ hist = [o \in Objs |->
        IF o = "o1" THEN <<[st |-> 0, v |-> {"o2"}]>>
        ELSE IF o = "o2" THEN <<[st |-> 0, v |-> {"o3"}]>>
        ELSE IF o = "o3" THEN <<[st |-> 0, v |-> {}]>>
        ELSE <<>>]
  /\ pend = NoPend
  /\ exists = {"o1", "o2", "o3"} /\ everUsed = exists /\ reclaimed = {}
  /\ allocN = 3
  /\ allocAt = [o \in Objs |-> IF o = "o1" THEN 1 ELSE IF o = "o2" THEN 2
                               ELSE IF o = "o3" THEN 3 ELSE 0]
  /\ snap = [r \in Readers |-> NOSNAP]
  /\ ram = [o \in Objs |-> IF o \in {"o1", "o2", "o3"} THEN {0} ELSE {}]
  /\ chains = {} /\ uninst = [o \in Objs |-> {}]
  /\ gcPhase = "idle" /\ E = 0 /\ Edur = 0 /\ frontier = 0 /\ pinned = FALSE
  /\ marked = {} /\ gray = {} /\ toReclaim = {}
  /\ badCut = FALSE /\ rebaseBroken = FALSE /\ installReclaimed = FALSE
  /\ scanOld = FALSE /\ scanPending = FALSE /\ reclaimWithSnap = FALSE

GcVars == <<gcPhase, E, Edur, frontier, pinned, marked, gray, toReclaim, cycles>>
Flags == <<badCut, rebaseBroken, installReclaimed, scanOld, scanPending, reclaimWithSnap>>

\* ---------------------------------------------------------------- snapshots
Begin(r) ==
  /\ up /\ snap[r] = NOSNAP
  /\ snap' = [snap EXCEPT ![r] = clock]
  /\ UNCHANGED <<clock, cr, up, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
                 ram, chains, uninst, GcVars, Flags>>

\* Finishing a snapshot prunes the RAM history no remaining pin needs.  The
\* committer's own snapshot stays registered until its commit is stamped.
End(r) ==
  /\ up /\ snap[r] # NOSNAP /\ (~pend.on \/ pend.r # r)
  /\ snap' = [snap EXCEPT ![r] = NOSNAP]
  /\ LET pins == {snap'[x] : x \in {y \in Readers : snap'[y] # NOSNAP}}
                 \cup (IF pinned THEN {E} ELSE {})
     IN ram' = [o \in Objs |-> Prune(o, pins)]
  /\ UNCHANGED <<clock, cr, up, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
                 chains, uninst, GcVars, Flags>>

\* ---------------------------------------------------------------- commits
\* Certification and the commit point in one step: the version is durable but
\* not yet stamped (visible); `Stamp` publishes it.  One commit at a time.
Durable(r, o, S, fresh) ==
  /\ up /\ ~pend.on /\ clock < MaxCommits /\ snap[r] # NOSNAP
  /\ fresh \in (Objs \ everUsed) \cup {NONE}
  /\ LET s == snap[r]
         reach == IF BugNoReadValidation THEN ReachAt(s) ELSE ReachStable(s)
         t == clock + 1
         F == IF fresh = NONE THEN {} ELSE {fresh}
     IN /\ o \in reach /\ Stable(o, s)               \* write-write conflict always checked
        /\ S \subseteq reach \cup F
        /\ hist' = [x \in Objs |->
                      IF x = o THEN Append(hist[x], [st |-> t, v |-> S])
                      ELSE IF x = fresh THEN <<[st |-> t, v |-> {}]>>
                      ELSE hist[x]]
        /\ pend' = [on |-> TRUE, r |-> r, o |-> o, fresh |-> fresh, t |-> t]
        /\ exists' = exists \cup F
        /\ everUsed' = everUsed \cup F
        /\ allocN' = allocN + Cardinality(F)
        /\ allocAt' = IF fresh = NONE THEN allocAt ELSE [allocAt EXCEPT ![fresh] = allocN + 1]
        /\ chains' = chains \cup {o} \cup F
  /\ UNCHANGED <<clock, cr, up, snap, reclaimed, ram, uninst, GcVars, Flags>>

Stamp ==
  /\ up /\ pend.on
  /\ clock' = pend.t /\ pend' = NoPend
  /\ ram' = [x \in Objs |-> IF x = pend.o \/ x = pend.fresh THEN ram[x] \cup {pend.t} ELSE ram[x]]
  \* Redo: an in-place update is an uninstalled image until installed (a
  \* creation is written out of place).
  /\ uninst' = IF Scheme = "Redo" THEN [uninst EXCEPT ![pend.o] = @ \cup {pend.t}] ELSE uninst
  /\ UNCHANGED <<cr, up, hist, exists, everUsed, reclaimed, allocN, allocAt, snap, chains,
                 GcVars, Flags>>

\* Redo: install the oldest uninstalled image once no pin needs the version it
\* overwrites (every pin at or above its stamp).
Install(o) ==
  /\ up /\ Scheme = "Redo" /\ uninst[o] # {}
  /\ \A p \in Pins : p >= Min(uninst[o])
  /\ uninst' = [uninst EXCEPT ![o] = @ \ {Min(uninst[o])}]
  /\ installReclaimed' = (installReclaimed \/ o \in reclaimed)
  /\ UNCHANGED <<clock, cr, up, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
                 snap, ram, chains, GcVars, badCut, rebaseBroken, scanOld, scanPending,
                 reclaimWithSnap>>

\* ---------------------------------------------------------------- collector
\* The old barrier: every GC step needs no open snapshot and no pending commit.
OldGate == ~BugOldBarrier \/ Quiet

\* E cut.  E is the visible stamp; the inventory (Zero's marker reads it) is
\* the durable state Edur.  Rule: no commit between its commit point and its
\* stamp, so the two agree.
Capture ==
  /\ up /\ gcPhase = "idle" /\ cycles < MaxCycles /\ OldGate
  /\ (~pend.on \/ BugCapturePending)
  /\ gcPhase' = "marking" /\ cycles' = cycles + 1
  /\ E' = clock /\ Edur' = MaxSt /\ frontier' = allocN /\ pinned' = InPlace
  /\ marked' = {Root} /\ gray' = {Root} /\ toReclaim' = {}
  /\ UNCHANGED <<clock, cr, up, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
                 snap, ram, chains, uninst, Flags>>

\* A marking slice: in-place homes are read through the version store at the
\* E stamp, out-of-place records from the E inventory.  No snapshot condition.
Scan(o) ==
  /\ up /\ gcPhase = "marking" /\ o \in gray /\ OldGate
  /\ LET val == IF InPlace THEN TruthAt(o, E) ELSE TruthAt(o, Edur) IN
     /\ badCut' = (badCut \/ val # TruthAt(o, Edur))
     /\ marked' = marked \cup val
     /\ gray' = (gray \ {o}) \cup (val \ marked)
  /\ scanOld' = (scanOld \/ \E p \in OpenSnaps : p < E)
  /\ scanPending' = (scanPending \/ pend.on)
  /\ UNCHANGED <<clock, cr, up, cycles, hist, pend, exists, everUsed, reclaimed, allocN,
                 allocAt, snap, ram, chains, uninst, gcPhase, E, Edur, frontier, pinned,
                 toReclaim, rebaseBroken, installReclaimed, reclaimWithSnap>>

MarkDone ==
  /\ up /\ gcPhase = "marking" /\ gray = {} /\ OldGate
  /\ gcPhase' = "closing"
  /\ UNCHANGED <<clock, cr, up, cycles, hist, pend, exists, everUsed, reclaimed, allocN,
                 allocAt, snap, ram, chains, uninst, E, Edur, frontier, pinned, marked, gray,
                 toReclaim, Flags>>

\* Closing, F seal and handoff: Keep(F) = Marked(E) u PostE; the reclaim set is
\* fixed here; the E pin ends.  Nothing is reclaimed yet.  No snapshot condition.
Finalize ==
  /\ up /\ gcPhase = "closing" /\ OldGate
  /\ LET postE == {o \in exists : allocAt[o] > frontier \/ ~BornBy(o, Edur)
                                  \/ (~InPlace /\ LastSt(o) > Edur)}
     IN toReclaim' = exists \ (marked \cup postE)
  /\ gcPhase' = "reclaiming" /\ pinned' = FALSE
  /\ UNCHANGED <<clock, cr, up, cycles, hist, pend, exists, everUsed, reclaimed, allocN,
                 allocAt, snap, ram, chains, uninst, E, Edur, frontier, marked, gray, Flags>>

\* Reclamation (forget, whole-dead retirement, copying): every open snapshot is
\* at or above E; the reclaimed objects' MVCC history goes with them; under Redo
\* none of them still has an uninstalled image.
Reclaim ==
  /\ up /\ gcPhase = "reclaiming" /\ OldGate
  /\ (BugReclaimIgnoresSnapshots \/ \A p \in OpenSnaps : p >= E)
  /\ (BugReclaimUninstalled \/ \A o \in toReclaim : uninst[o] = {})
  /\ exists' = exists \ toReclaim
  /\ reclaimed' = reclaimed \cup toReclaim
  /\ chains' = IF BugKeepCollectedHistory THEN chains ELSE chains \ toReclaim
  /\ ram' = IF BugKeepCollectedHistory THEN ram
            ELSE [o \in Objs |-> IF o \in toReclaim THEN {} ELSE ram[o]]
  /\ reclaimWithSnap' = (reclaimWithSnap \/ OpenSnaps # {})
  /\ gcPhase' = "idle" /\ marked' = {} /\ gray' = {} /\ toReclaim' = {}
  /\ UNCHANGED <<clock, cr, up, cycles, hist, pend, everUsed, allocN, allocAt, snap, uninst,
                 E, Edur, frontier, pinned, badCut, rebaseBroken, installReclaimed,
                 scanOld, scanPending>>

\* Full MVCC rebase: validates that every chained object is live, then drops
\* all history but the newest committed version.  Needs no snapshot, no pending
\* commit and no GC E pin.
Rebase ==
  /\ up /\ ~pend.on /\ ~pinned
  /\ (OpenSnaps = {} \/ BugRebaseWithSnapshots)
  /\ rebaseBroken' = (rebaseBroken \/ ~(chains \subseteq exists))
  /\ chains' = {}
  /\ ram' = [o \in Objs |-> IF BornBy(o, clock) /\ o \notin reclaimed
                            THEN {LastStamped(o)} ELSE {}]
  /\ UNCHANGED <<clock, cr, up, cycles, hist, pend, exists, everUsed, reclaimed, allocN,
                 allocAt, snap, uninst, GcVars, badCut, installReclaimed, scanOld,
                 scanPending, reclaimWithSnap>>

\* ---------------------------------------------------------------- crash
\* No snapshot and no RAM history survives.  The durable pending commit is
\* committed by recovery.  Marking is abandoned; a sealed F resumes.
Crash ==
  /\ up /\ cr < MaxCrashes
  /\ cr' = cr + 1 /\ up' = FALSE
  /\ snap' = [r \in Readers |-> NOSNAP]
  /\ clock' = MaxSt /\ pend' = NoPend
  /\ ram' = [o \in Objs |-> {}] /\ chains' = {}
  /\ uninst' = [o \in Objs |-> {}]                \* recovery replays the images
  /\ pinned' = FALSE
  /\ IF gcPhase = "marking"
     THEN /\ gcPhase' = "idle" /\ marked' = {} /\ gray' = {}
     ELSE UNCHANGED <<gcPhase, marked, gray>>
  /\ UNCHANGED <<cycles, hist, exists, everUsed, reclaimed, allocN, allocAt, E, Edur,
                 frontier, toReclaim, Flags>>

Recover ==
  /\ ~up /\ up' = TRUE
  /\ ram' = [o \in Objs |-> IF BornBy(o, clock) /\ o \in exists THEN {LastStamped(o)} ELSE {}]
  /\ UNCHANGED <<clock, cr, cycles, hist, pend, exists, everUsed, reclaimed, allocN, allocAt,
                 snap, chains, uninst, GcVars, Flags>>

Next ==
  \/ \E r \in Readers : Begin(r) \/ End(r)
  \/ \E r \in Readers, o \in Objs, S \in SUBSET Objs, f \in Objs \cup {NONE} : Durable(r, o, S, f)
  \/ Stamp
  \/ \E o \in Objs : Install(o) \/ Scan(o)
  \/ Capture \/ MarkDone \/ Finalize \/ Reclaim \/ Rebase \/ Crash \/ Recover

Spec == Init /\ [][Next]_vars

\* Every snapshot ends, every pending commit is stamped, and the collector and
\* the install service keep running when they can.  Begin is not fair: new
\* snapshots may keep overlapping forever.
Fairness ==
  /\ \A r \in Readers : WF_vars(End(r))
  /\ WF_vars(Stamp)
  /\ \A o \in Objs : WF_vars(Scan(o)) /\ WF_vars(Install(o))
  /\ WF_vars(MarkDone) /\ WF_vars(Finalize) /\ WF_vars(Reclaim)
LiveSpec == Spec /\ Fairness

\* ---------------------------------------------------------------- properties
TypeOK ==
  /\ clock \in 0..MaxCommits
  /\ gcPhase \in {"idle", "marking", "closing", "reclaiming"}
  /\ gray \subseteq marked /\ marked \subseteq Objs
  /\ exists \subseteq everUsed /\ reclaimed \subseteq everUsed
  /\ \A r \in Readers : snap[r] = NOSNAP \/ snap[r] \in 0..MaxCommits
  /\ \A o \in Objs : ram[o] \subseteq 0..MaxCommits /\ uninst[o] \subseteq 0..MaxCommits

\* Nothing reachable in the current (visible or durable) state is reclaimed.
NoLiveReclaimed == reclaimed \cap (ReachAt(clock) \cup ReachAt(MaxSt)) = {}

\* Nothing an open snapshot can reach is reclaimed.
SnapshotSafe == \A p \in OpenSnaps : ReachAt(p) \cap reclaimed = {}

\* Every version an open snapshot can read is still retained.
SnapshotReadable ==
  up => \A p \in OpenSnaps : \A o \in ReachAt(p) :
          BornBy(o, p) => (TruthSt(o, p) \in ram[o] \/ TruthSt(o, p) = LastStamped(o))

\* Each marker read is the version the E inventory stands for.
MarkerReadsCut == ~badCut
\* A full rebase never finds history of an object that is gone.
RebaseValid == ~rebaseBroken
\* Redo: no image is installed into the home of a reclaimed object.
NoInstallIntoReclaimed == ~installReclaimed

\* Liveness: a cycle that starts marking completes.
Progress == (gcPhase = "marking") ~> (gcPhase = "idle")

\* ---------------------------------------------------------------- witnesses
NoScanWithOldSnapshot == ~scanOld
NoScanWithPending == ~scanPending
NoReclaimWithSnapshot == ~reclaimWithSnap
=============================================================================
