---------------------------- MODULE InPlaceGcView ----------------------------
(* The collector's marker reads E versions through the in-place version store while
   commits update objects in place (Undo pre-images / Redo delayed install).
   See README.md. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Scheme, Objs, MaxCommits, MaxCrashes, MaxCycles,
          BugReadHome, BugNoPin, BugReleaseEarly, BugNoPostE,
          BugResumeAfterCrash, BugInstallIgnoresPin

ASSUME Scheme \in {"Undo", "Redo"}

Root == "o1"
NONE == "none"   \* no fresh object
NOPIN == 99      \* no E pin

VARIABLES clock, cr, cycles, up,
          hist, home, old, exists, everUsed, reclaimed,   \* heap
          gcPhase, E, pinE, marked, gray,                 \* collector
          badView, tracedUpd

vars == <<clock, cr, cycles, up, hist, home, old, exists, everUsed, reclaimed,
          gcPhase, E, pinE, marked, gray, badView, tracedUpd>>

\* ---------------------------------------------------------------- helpers
MaxRec(S) == CHOOSE x \in S : \A y \in S : y.st <= x.st
Versions(o) == {home[o]} \cup old[o]
\* Store read at stamp s: newest version with st <= s (an old version from the
\* store, or the home); falls back to the home if no such version is retained.
ReadAt(o, s) == LET c == {x \in Versions(o) : x.st <= s}
                IN IF c = {} THEN home[o] ELSE MaxRec(c)
Born(o) == hist[o] # <<>>
LastV(o) == IF Born(o) THEN hist[o][Len(hist[o])].v ELSE {}
TruthAt(o, s) == LET idx == {i \in 1..Len(hist[o]) : hist[o][i].st <= s}
                 IN hist[o][CHOOSE i \in idx : \A j \in idx : j <= i].v
BornAfter(o, s) == Born(o) /\ hist[o][1].st > s

RECURSIVE Iter(_, _)
Iter(S, n) == IF n = 0 THEN S ELSE Iter(S \cup UNION {LastV(o) : o \in S}, n - 1)
Reach == Iter({Root}, Cardinality(Objs))

NextSt(o, st) == LET c == {x.st : x \in {y \in Versions(o) : y.st > st}}
                 IN IF c = {} THEN 100 ELSE CHOOSE m \in c : \A k \in c : m <= k
\* The single pin predicate: version w (valid from w.st to the next version) is
\* needed iff the E pin lies inside that interval.
NeededByPin(o, w) == pinE # NOPIN /\ w.st <= pinE /\ pinE < NextSt(o, w.st)

\* ---------------------------------------------------------------- init
Init ==
  /\ clock = 0 /\ cr = 0 /\ cycles = 0 /\ up = TRUE
  /\ hist = [o \in Objs |->
        IF o = "o1" THEN <<[st |-> 0, v |-> {"o2"}]>>
        ELSE IF o = "o2" THEN <<[st |-> 0, v |-> {"o3"}]>>
        ELSE IF o = "o3" THEN <<[st |-> 0, v |-> {}]>>
        ELSE <<>>]
  /\ home = [o \in Objs |-> IF Born(o) THEN hist[o][1] ELSE [st |-> 0, v |-> {}]]
  /\ old = [o \in Objs |-> {}]
  /\ exists = {o \in Objs : Born(o)}
  /\ everUsed = {o \in Objs : Born(o)}
  /\ reclaimed = {}
  /\ gcPhase = "idle" /\ E = 0 /\ pinE = NOPIN /\ marked = {} /\ gray = {}
  /\ badView = FALSE /\ tracedUpd = FALSE

\* ---------------------------------------------------------------- mutator
\* One in-place transaction: updates o's references (possibly adding a fresh object).
Commit(o, S, fresh) ==
  /\ up /\ clock < MaxCommits
  /\ o \in Reach
  /\ fresh \in (Objs \ everUsed) \cup {NONE}
  /\ S \subseteq Reach \cup (IF fresh = NONE THEN {} ELSE {fresh})
  /\ LET t == clock + 1 IN
     /\ clock' = t
     /\ hist' = [x \in Objs |->
                  IF x = o THEN Append(hist[x], [st |-> t, v |-> S])
                  ELSE IF x = fresh THEN <<[st |-> t, v |-> {}]>>
                  ELSE hist[x]]
     /\ IF Scheme = "Undo"
        THEN \* pre-image registered, then the home overwritten
             /\ old' = [old EXCEPT ![o] = @ \cup {home[o]}]
             /\ home' = [x \in Objs |-> IF x = o THEN [st |-> t, v |-> S]
                                         ELSE IF x = fresh THEN [st |-> t, v |-> {}]
                                         ELSE home[x]]
        ELSE \* after-image kept uninstalled; a fresh object has nothing to protect
             /\ old' = [old EXCEPT ![o] = @ \cup {[st |-> t, v |-> S]}]
             /\ home' = [x \in Objs |-> IF x = fresh THEN [st |-> t, v |-> {}] ELSE home[x]]
  /\ everUsed' = everUsed \cup (IF fresh = NONE THEN {} ELSE {fresh})
  /\ exists' = exists \cup (IF fresh = NONE THEN {} ELSE {fresh})
  /\ UNCHANGED <<cr, cycles, up, reclaimed, gcPhase, E, pinE, marked, gray, badView, tracedUpd>>

\* Undo: retire a pre-image no pin needs.
Retire(o, w) ==
  /\ up /\ Scheme = "Undo" /\ w \in old[o] /\ ~NeededByPin(o, w)
  /\ old' = [old EXCEPT ![o] = @ \ {w}]
  /\ UNCHANGED <<clock, cr, cycles, up, hist, home, exists, everUsed, reclaimed, gcPhase, E,
                 pinE, marked, gray, badView, tracedUpd>>

\* Redo: install the oldest uninstalled image when no pin needs the home version.
Install(o) ==
  /\ up /\ Scheme = "Redo" /\ old[o] # {}
  /\ LET u == CHOOSE x \in old[o] : \A y \in old[o] : x.st <= y.st IN
     /\ \/ BugInstallIgnoresPin
        \/ ~(pinE # NOPIN /\ home[o].st <= pinE /\ pinE < u.st)
     /\ home' = [home EXCEPT ![o] = u]
     /\ old' = [old EXCEPT ![o] = @ \ {u}]
  /\ UNCHANGED <<clock, cr, cycles, up, hist, exists, everUsed, reclaimed, gcPhase, E, pinE,
                 marked, gray, badView, tracedUpd>>

\* ---------------------------------------------------------------- collector
Capture ==
  /\ up /\ gcPhase = "idle" /\ cycles < MaxCycles
  /\ gcPhase' = "marking" /\ cycles' = cycles + 1
  /\ E' = clock
  /\ pinE' = IF BugNoPin THEN NOPIN ELSE clock
  /\ marked' = {Root} /\ gray' = {Root}
  /\ UNCHANGED <<clock, cr, up, hist, home, old, exists, everUsed, reclaimed, badView, tracedUpd>>

Scan(o) ==
  /\ up /\ gcPhase = "marking" /\ o \in gray
  /\ LET val == IF BugReadHome THEN home[o].v ELSE ReadAt(o, E).v IN
     /\ badView' = (badView \/ BornAfter(o, E) \/ (~BornAfter(o, E) /\ val # TruthAt(o, E)))
     /\ tracedUpd' = (tracedUpd \/ (~BornAfter(o, E) /\ val = TruthAt(o, E) /\ val # LastV(o)))
     /\ marked' = marked \cup val
     /\ gray' = (gray \ {o}) \cup (val \ marked)
  /\ UNCHANGED <<clock, cr, cycles, up, hist, home, old, exists, everUsed, reclaimed, gcPhase,
                 E, pinE>>

\* Control only: the pin is dropped while the marker is still reading.
ReleaseEarly ==
  /\ up /\ BugReleaseEarly /\ gcPhase = "marking" /\ gray # {} /\ pinE # NOPIN
  /\ pinE' = NOPIN
  /\ UNCHANGED <<clock, cr, cycles, up, hist, home, old, exists, everUsed, reclaimed, gcPhase,
                 E, marked, gray, badView, tracedUpd>>

\* Marking complete: the marks of E are durable; closing (F preparation) follows
\* and may interleave with commits.  Closing reads record versions only.
MarkDone ==
  /\ up /\ gcPhase = "marking" /\ gray = {}
  /\ gcPhase' = "closing"
  /\ UNCHANGED <<clock, cr, cycles, up, hist, home, old, exists, everUsed, reclaimed,
                 E, pinE, marked, gray, badView, tracedUpd>>

\* Exclusive finalize: no commit interleaves.  Keep(F) = Marked(E) u PostE.
Finalize ==
  /\ up /\ gcPhase = "closing"
  /\ LET postE == {o \in exists : BornAfter(o, E)}
         keep == IF BugNoPostE THEN marked ELSE marked \cup postE
     IN /\ exists' = exists \cap keep
        /\ reclaimed' = reclaimed \cup (exists \ keep)
  /\ pinE' = NOPIN /\ gcPhase' = "idle" /\ marked' = {}
  /\ UNCHANGED <<clock, cr, cycles, up, hist, home, old, everUsed, E, gray, badView, tracedUpd>>

\* ---------------------------------------------------------------- crash
Crash ==
  /\ up /\ cr < MaxCrashes
  /\ cr' = cr + 1 /\ up' = FALSE
  /\ old' = [o \in Objs |-> {}]               \* RAM chains are discarded
  /\ IF gcPhase = "closing"
     THEN /\ pinE' = NOPIN                          \* E complete: durable marks resume
          /\ UNCHANGED <<gcPhase, marked, gray>>    \* closing without the (RAM) store
     ELSE IF BugResumeAfterCrash /\ gcPhase = "marking"
     THEN /\ pinE' = IF BugNoPin THEN NOPIN ELSE E   \* cycle state (marks) resumes
          /\ UNCHANGED <<gcPhase, marked, gray>>
     ELSE /\ pinE' = NOPIN                          \* cycle abandoned, to be recaptured
          /\ gcPhase' = "idle" /\ marked' = {} /\ gray' = {}
  /\ UNCHANGED <<clock, cycles, hist, home, exists, everUsed, reclaimed, E, badView, tracedUpd>>

Recover ==
  /\ ~up /\ up' = TRUE
  /\ IF Scheme = "Redo"        \* replay the newest committed image of each object
     THEN home' = [o \in Objs |-> IF Born(o) /\ hist[o][Len(hist[o])].st > home[o].st
                                  THEN hist[o][Len(hist[o])] ELSE home[o]]
     ELSE UNCHANGED home       \* Undo: the home already holds the newest committed image
  /\ UNCHANGED <<clock, cr, cycles, hist, old, exists, everUsed, reclaimed, gcPhase, E, pinE,
                 marked, gray, badView, tracedUpd>>

Next ==
  \/ \E o \in Objs, S \in SUBSET Objs, f \in Objs \cup {NONE} : Commit(o, S, f)
  \/ \E o \in Objs : (Install(o) \/ Scan(o))
  \/ \E o \in Objs : \E w \in old[o] : Retire(o, w)
  \/ Capture \/ ReleaseEarly \/ MarkDone \/ Finalize \/ Crash \/ Recover

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------- properties
TypeOK ==
  /\ clock \in 0..MaxCommits
  /\ gcPhase \in {"idle", "marking", "closing"}
  /\ marked \subseteq Objs /\ gray \subseteq marked
  /\ exists \subseteq everUsed /\ reclaimed \subseteq everUsed
  /\ \A o \in Objs : /\ home[o].v \subseteq Objs
                     /\ \A x \in old[o] : x.v \subseteq Objs

NoLiveReclaimed == reclaimed \cap Reach = {}
EViewConsistent == ~badView

\* The latest committed version is always reconstructible (current readers).
StoreLatestCorrect ==
  up => \A o \in Objs : Born(o) => MaxRec(Versions(o)).v = LastV(o)

\* While the E pin is held the store reproduces the E version of every object
\* that existed at E.
EViewAvailable ==
  (up /\ gcPhase = "marking" /\ pinE # NOPIN) =>
    \A o \in Objs : (Born(o) /\ ~BornAfter(o, E)) => ReadAt(o, E).v = TruthAt(o, E)

\* Redo: while the E pin is held the home of an E-existing object is not ahead of E.
NoInstallWhileEPinned ==
  (up /\ Scheme = "Redo" /\ gcPhase = "marking" /\ pinE # NOPIN) =>
    \A o \in Objs : (Born(o) /\ ~BornAfter(o, E)) => home[o].st <= E

\* Undo: while the E pin is held the pre-image of an E-existing, updated object is kept.
NoDropWhileEPinned ==
  (up /\ Scheme = "Undo" /\ gcPhase = "marking" /\ pinE # NOPIN) =>
    \A o \in Objs : (Born(o) /\ ~BornAfter(o, E)) => ReadAt(o, E).st <= E

\* An unfinished cycle never survives a crash (it is recaptured, not resumed).
MarkingHoldsPin == (gcPhase = "marking" /\ up) => pinE # NOPIN

\* ---------------------------------------------------------------- witness
NoUpdatedTraced == ~tracedUpd
\* Reachable: a crash after E marking completed, closing resumed and finalized.
NoResumedClosing == ~(up /\ gcPhase = "closing" /\ cr > 0 /\ pinE = NOPIN)
=============================================================================
