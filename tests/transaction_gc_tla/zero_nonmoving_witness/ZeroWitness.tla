---------------------------- MODULE ZeroWitness ----------------------------
(***************************************************************************)
(* Survivor certification of a Zero-logging control capture with           *)
(* object-table addressing: a Compacting cycle copies every survivor still *)
(* at its ordinary publication (GCRL2); a NonMoving cycle certifies it     *)
(* where it lies (a GCIP1 witness carried by the seal). After the seal is  *)
(* selected, ControlRetire retires the covered LPs and every object chunk  *)
(* below the floor that no seal-named record or resident source occupies.  *)
(* Recovery names an object by a retained LP, a carried certificate of the *)
(* selected seal, or a committed standalone copy of a named record.        *)
(*                                                                         *)
(* Durable: records and their bytes, retired chunks and LPs, the selected  *)
(* seal, committed standalone copies, the application truth (ghost).       *)
(* RAM (lost by a crash): the resident directory, proposed carriers, the   *)
(* cycle phase. Every invariant is a statement about recovery from the     *)
(* current durable state, so it covers a crash at every step; the Crash    *)
(* action additionally checks the restart paths.                           *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS Mode1, Mode2, \* reclamation of cycles 1 and 2: "NonMoving" | "Compacting"
          Fault,      \* "none" or one named negative control
          MaxWrites   \* bound on mutator commits

Modes == <<Mode1, Mode2>>
Cycles == Len(Modes)
Objects == {1, 2, 3, 4}
TailChunk == 4                         \* writable application tail chunk, never below the floor
AppBelow == {1, 2, 3}             \* application chunks below the object floor
CopyChunk(k) == 4 + k             \* GC_COPY_STREAM chunk of cycle k
CopyChunks == {CopyChunk(k) : k \in 1..Cycles}
Bad(f) == Fault = f

\* Initial placement: chunk 1 holds live 1 beside dead 3 (mixed), chunk 2
\* holds only dead 4 (wholly dead), chunk 3 holds only live 2.
InitRecs == << [o |-> 1, v |-> 1, c |-> 1, gen |-> 0, src |-> 0],
               [o |-> 3, v |-> 1, c |-> 1, gen |-> 0, src |-> 0],
               [o |-> 4, v |-> 1, c |-> 2, gen |-> 0, src |-> 0],
               [o |-> 2, v |-> 1, c |-> 3, gen |-> 0, src |-> 0] >>

VARIABLES recs, cont, lpRetired, retired, sealed, sealCut, sealCycle,
          proposed, resident, eRec, survivors, todo, truth, live,
          phase, cycle, writes, crashed, compacted
vars == <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle,
          proposed, resident, eRec, survivors, todo, truth, live,
          phase, cycle, writes, crashed, compacted>>

Ids == 1..Len(recs)
Mode == Modes[cycle]
Kind(x) == x.kind

Init ==
  /\ recs = InitRecs
  /\ cont = [i \in 1..4 |-> 1]
  /\ lpRetired = {}
  /\ retired = {}
  /\ sealed = {}            \* carriers of the selected seal: [o, r, kind, chk]
  /\ sealCut = 0            \* LPs (record ids) the selected seal covers
  /\ sealCycle = 0
  /\ proposed = {}
  /\ resident = [o \in Objects |-> CHOOSE i \in 1..4 : InitRecs[i].o = o]
  /\ eRec = resident
  /\ survivors = {}
  /\ todo = {}
  /\ truth = [o \in Objects |-> 1]
  /\ live = {1, 2}
  /\ phase = "idle"
  /\ cycle = 1
  /\ writes = 0
  /\ crashed = FALSE
  /\ compacted = FALSE

(* ---------------- recovery from the durable state ---------------------- *)
OrdinaryNamed(o) == {i \in Ids : recs[i].o = o /\ recs[i].gen = 0 /\ i \notin lpRetired}
SealNamed(o) == {x.r : x \in {y \in sealed : y.o = o}}
Step(S) == S \cup {i \in Ids : recs[i].gen > 0 /\ i \notin lpRetired /\ recs[i].src \in S}
Named(o) == Step(Step(Step(OrdinaryNamed(o) \cup SealNamed(o))))
Better(i, j) == recs[i].v > recs[j].v \/ (recs[i].v = recs[j].v /\ recs[i].gen >= recs[j].gen)
Recovered(o) == IF Named(o) = {} THEN 0
                ELSE CHOOSE i \in Named(o) : \A j \in Named(o) : Better(i, j)

(* ---------------- mutator (never inside the postmark) ------------------ *)
MutatorPhase == phase \in {"idle", "mark"}
NewRecord(o, val) ==
  /\ recs' = Append(recs, [o |-> o, v |-> truth[o] + 1, c |-> TailChunk, gen |-> 0, src |-> 0])
  /\ cont' = Append(cont, val)

Write(o) ==
  /\ MutatorPhase /\ writes < MaxWrites /\ o \in live
  /\ writes' = writes + 1
  /\ truth' = [truth EXCEPT ![o] = @ + 1]
  /\ IF Bad("mutableHomes") /\ resident[o] # 0
       \* An in-place home: the commit overwrites the record a seal may name.
       THEN /\ recs' = [recs EXCEPT ![resident[o]].v = truth[o] + 1]
            /\ cont' = [cont EXCEPT ![resident[o]] = truth[o] + 1]
            /\ lpRetired' = lpRetired \ {resident[o]}
            /\ UNCHANGED resident
       ELSE /\ NewRecord(o, truth[o] + 1)
            /\ resident' = [resident EXCEPT ![o] = Len(recs) + 1]
            /\ UNCHANGED lpRetired
  /\ UNCHANGED <<retired, sealed, sealCut, sealCycle, proposed, eRec, survivors,
                 todo, live, phase, cycle, crashed, compacted>>

\* Dropping 2 unlinks it from root 1: a new version of 1 (Zero: out of place).
Drop ==
  /\ MutatorPhase /\ writes < MaxWrites /\ 2 \in live
  /\ writes' = writes + 1
  /\ live' = live \ {2}
  /\ truth' = [truth EXCEPT ![1] = @ + 1]
  /\ NewRecord(1, truth[1] + 1)
  /\ resident' = [resident EXCEPT ![1] = Len(recs) + 1]
  /\ UNCHANGED <<lpRetired, retired, sealed, sealCut, sealCycle, proposed, eRec,
                 survivors, todo, phase, cycle, crashed, compacted>>

(* ---------------- the cycle ------------------------------------------- *)
StartMark ==
  /\ phase = "idle" /\ cycle <= Cycles
  /\ phase' = "mark" /\ survivors' = live /\ eRec' = resident
  /\ compacted' = FALSE
  /\ UNCHANGED <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle, proposed,
                 resident, todo, truth, live, cycle, writes, crashed>>

\* F handoff: objects live at E survive this cycle even if dropped since.
EndMark ==
  /\ phase = "mark" /\ phase' = "wholeDead"
  /\ UNCHANGED <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle, proposed,
                 resident, eRec, survivors, todo, truth, live, cycle, writes, crashed,
                 compacted>>

\* Retire a chunk below the floor all of whose records belong to dead
\* identities (every physical version of a survivor keeps its chunk).
WholeDeadChunk(c) ==
  /\ phase = "wholeDead" /\ c \in AppBelow \ retired
  /\ \A i \in Ids : recs[i].c = c => recs[i].o \notin survivors
  /\ retired' = retired \cup {c}
  /\ UNCHANGED <<recs, cont, lpRetired, sealed, sealCut, sealCycle, proposed, resident,
                 eRec, survivors, todo, truth, live, phase, cycle, writes, crashed,
                 compacted>>

EndWholeDead ==
  /\ phase = "wholeDead"
  /\ \A c \in AppBelow \ retired : \E i \in Ids : recs[i].c = c /\ recs[i].o \in survivors
  /\ phase' = "prepare" /\ todo' = survivors /\ proposed' = {}
  /\ UNCHANGED <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle, resident,
                 eRec, survivors, truth, live, cycle, writes, crashed, compacted>>

\* The current record the capture certifies (the resident directory), or the
\* E record under the staleWitness control.
Source(o) == IF Bad("staleWitness") THEN eRec[o] ELSE resident[o]
\* Committed standalone GCRL2 copies of the current cycle (in the copy
\* context before the seal; a restarted preparation reuses them).
CommittedCopies(o) ==
  {[o |-> o, r |-> i, kind |-> "copy", chk |-> cont[i]] :
     i \in {j \in Ids : recs[j].gen > 0 /\ recs[j].o = o /\ j \notin lpRetired}}
Existing(o) == {x \in sealed \cup CommittedCopies(o) : x.o = o /\ x.r = Source(o)}
Reusable(x) == x.kind = "copy" \/ Mode = "NonMoving" \/ Bad("reuseWitness")

Prepare(o) ==
  /\ phase = "prepare" /\ o \in todo
  /\ todo' = todo \ {o}
  /\ IF \E x \in Existing(o) : Reusable(x)
       THEN \* carry the committed certificate forward unchanged
            /\ proposed' = IF Bad("dropCarried") /\ cycle > 1 THEN proposed
                           ELSE proposed \cup {CHOOSE x \in Existing(o) : Reusable(x)}
            /\ UNCHANGED <<recs, cont, resident>>
       ELSE IF Mode = "NonMoving"
         THEN \* witness where it lies: no write, no LP
              /\ proposed' = proposed \cup
                   {[o |-> o, r |-> Source(o), kind |-> "witness", chk |-> cont[Source(o)]]}
              /\ UNCHANGED <<recs, cont, resident>>
         ELSE \* copy, read back, commit a standalone GCRL2 LP, redirect
              /\ recs' = Append(recs, [o |-> o, v |-> recs[Source(o)].v, c |-> CopyChunk(cycle),
                                       gen |-> recs[Source(o)].gen + 1, src |-> Source(o)])
              /\ cont' = Append(cont, cont[Source(o)])
              /\ resident' = [resident EXCEPT ![o] = Len(recs) + 1]
              /\ proposed' = proposed \cup
                   {[o |-> o, r |-> Len(recs) + 1, kind |-> "copy", chk |-> cont[Source(o)]]}
  /\ UNCHANGED <<lpRetired, retired, sealed, sealCut, sealCycle, eRec, survivors, truth,
                 live, phase, cycle, writes, crashed, compacted>>

\* The Check phase: the carriers name exactly the survivors' resident records.
CheckOK == \A o \in survivors : \E x \in proposed : x.o = o /\ x.r = resident[o]
SkipCheck == Bad("dropCarried") \/ Bad("staleWitness")

\* The seal is the commit point: one atomic selection that covers every LP.
Seal ==
  /\ phase = "prepare" /\ todo = {}
  /\ CheckOK \/ SkipCheck
  /\ sealed' = proposed /\ sealCut' = Len(recs) /\ sealCycle' = cycle
  /\ proposed' = {} /\ phase' = "retire"
  /\ UNCHANGED <<recs, cont, lpRetired, retired, resident, eRec, survivors, todo, truth,
                 live, cycle, writes, crashed, compacted>>

Protected ==
  IF Bad("noProtect")
    THEN {recs[x.r].c : x \in {y \in sealed : y.kind = "copy"}}
    ELSE {recs[x.r].c : x \in sealed} \cup {recs[resident[o]].c : o \in survivors}
\* A GC_COPY chunk exists once a copy was written into it.
UsedCopyChunks == {c \in CopyChunks : \E i \in Ids : recs[i].c = c}
Candidates == ((AppBelow \cup UsedCopyChunks) \ retired) \ Protected
CoveredLps == {i \in 1..sealCut : i \notin lpRetired}

RetireLp(i) ==
  /\ \/ phase = "retire" /\ i \in CoveredLps
     \/ Bad("earlyRetire") /\ phase = "prepare" /\ i \in Ids \ lpRetired
  /\ lpRetired' = lpRetired \cup {i}
  /\ UNCHANGED <<recs, cont, retired, sealed, sealCut, sealCycle, proposed, resident,
                 eRec, survivors, todo, truth, live, phase, cycle, writes, crashed,
                 compacted>>

RetireChunk(c) ==
  /\ phase = "retire" /\ c \in Candidates
  /\ retired' = retired \cup {c}
  /\ UNCHANGED <<recs, cont, lpRetired, sealed, sealCut, sealCycle, proposed, resident,
                 eRec, survivors, todo, truth, live, phase, cycle, writes, crashed,
                 compacted>>

Finish ==
  /\ phase = "retire" /\ CoveredLps = {} /\ Candidates = {}
  /\ compacted' = (Mode = "Compacting")
  /\ phase' = "idle" /\ cycle' = cycle + 1 /\ survivors' = {}
  /\ UNCHANGED <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle, proposed,
                 resident, eRec, todo, truth, live, writes, crashed>>

\* One process crash anywhere: RAM is rebuilt from recovery. A cycle whose
\* seal is selected resumes retirement from it (survivors = what the seal
\* names); otherwise the cycle restarts from a fresh mark.
Crash ==
  /\ ~crashed /\ cycle <= Cycles
  /\ crashed' = TRUE
  /\ resident' = [o \in Objects |-> Recovered(o)]
  /\ proposed' = {} /\ todo' = {}
  /\ IF sealCycle = cycle /\ phase = "retire"
       THEN /\ phase' = "retire" /\ survivors' = {x.o : x \in sealed}
       ELSE /\ phase' = "idle" /\ survivors' = {}
  /\ UNCHANGED <<recs, cont, lpRetired, retired, sealed, sealCut, sealCycle, eRec, truth,
                 live, cycle, writes, compacted>>

Done == cycle > Cycles /\ UNCHANGED vars

Next ==
  \/ \E o \in Objects : Write(o) \/ Prepare(o)
  \/ Drop \/ StartMark \/ EndMark \/ EndWholeDead \/ Seal \/ Finish \/ Crash
  \/ \E c \in AppBelow \cup CopyChunks : WholeDeadChunk(c) \/ RetireChunk(c)
  \/ \E i \in 1..(4 + MaxWrites + 2 * Cycles * 2) : RetireLp(i)
  \/ Done

Spec == Init /\ [][Next]_vars
     /\ WF_vars(StartMark \/ EndMark \/ EndWholeDead \/ Seal \/ Finish
                \/ \E o \in Objects : Prepare(o)
                \/ \E c \in AppBelow \cup CopyChunks : WholeDeadChunk(c) \/ RetireChunk(c)
                \/ \E i \in 1..(4 + MaxWrites + 2 * Cycles * 2) : RetireLp(i))

(* ---------------- properties ------------------------------------------ *)
TypeOK == /\ cycle \in 1..(Cycles + 1)
          /\ retired \subseteq AppBelow \cup CopyChunks
          /\ phase \in {"idle", "mark", "wholeDead", "prepare", "retire"}

\* Recovery from the durable state finds every live object at a present
\* record holding its newest committed value.
LiveRecoverable ==
  \A o \in live : LET r == Recovered(o) IN
    r # 0 /\ recs[r].c \notin retired /\ cont[r] = truth[o]

\* Every carrier of the selected seal still matches the bytes it names
\* (a witness or copy certificate checksums immutable bytes).
CarriersMatchBytes ==
  \A x \in sealed : x.o \in live => cont[x.r] = x.chk

\* A NonMoving cycle never creates a copy.
NonMovingCopiesNothing ==
  \A i \in Ids : recs[i].gen > 0 => Modes[recs[i].c - 4] = "Compacting"

\* After a Compacting cycle no live record is left in an application chunk
\* below the floor: the later compacting cycle compacts what NonMoving kept.
CompactingMovesSurvivors ==
  compacted => \A o \in live : recs[resident[o]].c \notin AppBelow

Progress == <>(cycle > Cycles)

\* Reachability witnesses (expected to be violated).
NeverRetireSuperseded ==   \* NonMoving ControlRetire frees a chunk of superseded/dead records
  ~(1 \in retired /\ \A k \in 1..Cycles : Modes[k] = "NonMoving")
NeverKeepMixed ==          \* NonMoving keeps the mixed chunk of a live record
  ~(cycle > Cycles /\ 1 \notin retired /\ recs[resident[1]].c = 1)
NeverCrashAfterSeal == ~(crashed /\ sealCycle > 0 /\ phase = "retire")
=============================================================================
