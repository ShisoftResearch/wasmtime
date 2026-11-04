---------------------------- MODULE RetainedCut ----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Fault, FreshStream, CarriedBaseline
ASSUME Fault \in {"none", "total-cut", "latest-only", "body-only", "raw-body"}
       /\ FreshStream \in BOOLEAN
       /\ CarriedBaseline \in BOOLEAN

\* One entry/LP per modeled transaction. Slots stand for generation-qualified
\* closed ReplayPositions, not current application commit-count telemetry.
Objects == {1, 2}
Records == 1..5
Streams == {1, 2}
Meta == [r \in Records |->
  CASE r = 1 -> [object |-> 1, version |-> 1, stream |-> 1, slot |-> 1, layout |-> 1]
    [] r = 2 -> [object |-> 2, version |-> 1, stream |-> IF FreshStream THEN 1 ELSE 2,
                 slot |-> IF FreshStream THEN 2 ELSE 1, layout |-> 2]
    [] r = 3 -> [object |-> 1, version |-> 2, stream |-> 2,
                 slot |-> IF FreshStream \/ CarriedBaseline THEN 1 ELSE 2, layout |-> 1]
    [] r = 4 -> [object |-> 1, version |-> 3, stream |-> 1,
                 slot |-> IF CarriedBaseline THEN 1 ELSE IF FreshStream THEN 3 ELSE 2, layout |-> 1]
    [] r = 5 -> [object |-> 2, version |-> 2, stream |-> 2,
                 slot |-> IF FreshStream \/ CarriedBaseline THEN 2 ELSE 3, layout |-> 2]]
Dep(k, n) == <<k, n>>
Initial == {1, 2}
ProofDeps(r) == IF CarriedBaseline /\ r \in Initial THEN {Dep("base", 0)}
               ELSE {Dep("lp", r)}
Resources == {Dep("body", r) : r \in Records}
          \cup {Dep("lp", r) : r \in Records}
          \cup {Dep("layout", o) : o \in Objects}
          \cup {Dep("base", 0)}
Deps(rs) == {Dep("body", r) : r \in rs}
         \cup UNION {ProofDeps(r) : r \in rs}
         \cup {Dep("layout", Meta[r].layout) : r \in rs}
BodyPresent(p, r) == Dep("body", r) \in p
ProofPresent(p, r) == ProofDeps(r) \subseteq p
Complete(p, r) == Deps({r}) \subseteq p
Highest(rs) == {r \in rs :
  ~\E q \in rs : Meta[q].object = Meta[r].object /\ Meta[q].version > Meta[r].version}
Cut == [st \in Streams |-> IF CarriedBaseline THEN 0
        ELSE IF FreshStream THEN (IF st = 1 THEN 2 ELSE 0) ELSE 1]
Baseline(rs) == IF CarriedBaseline THEN rs \cap Initial ELSE {}
AtCut(rs, c) == Baseline(rs) \cup {r \in rs : Meta[r].slot <= c[Meta[r].stream]}
CutSelection(rs, c) == Highest(
  IF Fault = "total-cut" THEN Baseline(rs) \cup {r \in rs : Meta[r].slot <= c[1] + c[2]}
  ELSE AtCut(rs, c))
\* Immutable initial records are the abstract replay baseline. No source
\* compaction/stream forgetting is permitted until a replacement authority.
EExpected == Initial

VARIABLE s
vars == <<s>>
Init == s = [physical |-> Deps(Initial), committed |-> Initial,
  cutDurable |-> FALSE, checkpoint |-> FALSE, ramE |-> {},
  step |-> 0, tx |-> "idle", candidate |-> 0,
  phase |-> "capture", copies |-> {}, sealed |-> FALSE,
  crashes |-> 0, recoveries |-> 0, currentSeen |-> Initial,
  viewSeen |-> Initial, lateCommit |-> FALSE, event |-> "Init"]

Accepted == {r \in s.committed : ProofPresent(s.physical, r)}
ActualCurrent == Highest(s.committed)
SelectedCurrent == Highest(
  IF Fault = "raw-body" THEN {r \in Records : BodyPresent(s.physical, r)}
  ELSE Accepted)
SelectedE == CutSelection(Accepted, Cut)
RequiredCurrent == Deps(ActualCurrent)
RequiredE == IF s.cutDurable /\ ~s.sealed THEN Deps(s.ramE) ELSE {}
ActiveCandidate == IF s.tx \in {"prepared", "published"} THEN {s.candidate} ELSE {}

Capture ==
  /\ s.phase = "capture"
  /\ s' = [s EXCEPT !.cutDurable = TRUE, !.checkpoint = TRUE,
    !.ramE = EExpected, !.phase = "mark", !.event = "Capture"]
Begin ==
  /\ s.phase = "mark" /\ s.tx = "idle" /\ s.step < 3
  /\ s' = [s EXCEPT !.tx = "private",
    !.candidate = CASE s.step = 0 -> 3 [] s.step = 1 -> 5 [] OTHER -> 4,
    !.event = "Begin"]
Prepare ==
  /\ s.phase = "mark" /\ s.tx = "private"
  /\ s' = [s EXCEPT
    !.physical = @ \cup (Deps({s.candidate}) \ {Dep("lp", s.candidate)}),
    !.tx = "prepared", !.event = "Prepare"]
Commit ==
  /\ s.phase = "mark" /\ s.tx = "prepared" /\ s.candidate # 5
  /\ s' = [s EXCEPT !.physical = @ \cup {Dep("lp", s.candidate)},
    !.committed = @ \cup {s.candidate}, !.tx = "published", !.step = @ + 1,
    !.lateCommit = (@ \/ s.recoveries > 0), !.event = "Commit"]
Ack ==
  /\ s.phase = "mark" /\ s.tx = "published"
  /\ s' = [s EXCEPT !.tx = "idle", !.candidate = 0, !.event = "Ack"]
Abort ==
  /\ s.phase = "mark" /\ s.tx \in {"private", "prepared"}
  /\ s' = [s EXCEPT !.tx = "idle", !.candidate = 0, !.step = @ + 1,
    !.event = "Abort"]

Read ==
  /\ s.phase = "mark" /\ s.tx = "idle"
  /\ s' = [s EXCEPT !.currentSeen = SelectedCurrent, !.viewSeen = SelectedE,
    !.event = "Read"]

\* Reclamation is independent of the assertions below. The candidate rule
\* protects explicit E/current/private dependencies, not a ghost live closure.
Reclaim(dep) ==
  /\ s.phase \in {"mark", "copy", "done"} /\ s.tx = "idle"
  /\ dep \in s.physical
  /\ dep \notin RequiredCurrent \cup Deps(ActiveCandidate)
  /\ (s.sealed \/ CASE Fault = "latest-only" -> TRUE
       [] Fault = "body-only" -> dep \notin {Dep("body", r) : r \in s.ramE}
       [] OTHER -> dep \notin RequiredE)
  /\ s' = [s EXCEPT !.physical = @ \ {dep}, !.event = "Reclaim"]

PrepareCopy ==
  /\ s.phase = "mark" /\ s.tx = "idle" /\ s.step = 3
  /\ s' = [s EXCEPT !.copies = ActualCurrent, !.phase = "copy",
    !.event = "PrepareCopy"]
Seal ==
  /\ s.phase = "copy"
  /\ Deps(s.copies) \subseteq s.physical
  /\ s' = [s EXCEPT !.sealed = TRUE, !.phase = "done", !.ramE = {},
    !.event = "Seal"]

\* Copies model an already persisted replacement image, and Seal models its
\* durable authority. Current-body relocation addresses are abstracted away.
\* Crash can lose a commit acknowledgement. Only the current private attempt
\* is abandoned; later application transactions remain enabled after recovery.
Crash ==
  /\ s.phase \in {"mark", "copy"} /\ s.crashes = 0
  /\ s' = [s EXCEPT !.phase = "recovery", !.ramE = {},
    !.step = IF s.tx \in {"private", "prepared"} THEN @ + 1 ELSE @,
    !.tx = "idle", !.candidate = 0, !.crashes = 1, !.event = "Crash"]
Recover ==
  /\ s.phase = "recovery"
  /\ s' = [s EXCEPT !.ramE = SelectedE, !.phase = "mark",
    !.copies = {}, !.recoveries = @ + 1, !.event = "Recover"]

Application == Begin \/ Prepare \/ Commit \/ Ack \/ Abort
Maintenance == Capture \/ PrepareCopy \/ Seal \/ Recover
Next == Application \/ Maintenance \/ Read \/ Crash
     \/ (\E dep \in Resources : Reclaim(dep)) \/ (s.phase = "done" /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Application) /\ WF_vars(Maintenance)

TypeOK == /\ s.physical \subseteq Resources /\ s.committed \subseteq Records
  /\ s.cutDurable \in BOOLEAN /\ s.checkpoint \in BOOLEAN
  /\ s.ramE \subseteq Records /\ s.step \in 0..3
  /\ s.tx \in {"idle", "private", "prepared", "published"}
  /\ s.candidate \in 0..5 /\ s.phase \in {"capture", "mark", "copy", "done", "recovery"}
  /\ s.copies \subseteq Records /\ s.sealed \in BOOLEAN
  /\ s.crashes \in 0..1 /\ s.recoveries \in 0..1
  /\ s.currentSeen \subseteq Records /\ s.viewSeen \subseteq Records
  /\ s.lateCommit \in BOOLEAN
CurrentAvailable == Deps(ActualCurrent) \subseteq s.physical
ObjectVersion(rs, o) == LET vs == {Meta[r].version : r \in {q \in rs : Meta[q].object = o}}
  IN IF vs = {} THEN 0 ELSE CHOOSE v \in vs : \A w \in vs : v >= w
VersionDelta == {o \in Objects : ObjectVersion(ActualCurrent, o) # ObjectVersion(EExpected, o)}
PublishedAfterE == {Meta[r].object : r \in s.committed \ Initial}
DeltaMatchesPublications == VersionDelta = PublishedAfterE
ViewAvailable == s.checkpoint /\ ~s.sealed => Deps(EExpected) \subseteq s.physical
SnapshotSelection == s.cutDurable /\ ~s.sealed => SelectedE = EExpected
PrivateInvisible == s.phase \in {"mark", "done"} /\ s.tx = "idle" => SelectedCurrent = ActualCurrent
RecoveredView == s.phase = "mark" /\ s.recoveries > 0 => s.ramE = EExpected
CheckpointContext == s.checkpoint => s.cutDurable
ReplacementCurrent == s.sealed => s.copies = ActualCurrent
EventuallySeals == <>s.sealed
NoRestartWriterWitness == ~(s.sealed /\ s.lateCommit)
=============================================================================
