----------------------- MODULE RetainedTransactions -----------------------
EXTENDS Integers, FiniteSets
CONSTANTS Scenario, Fault, MaxCrashes, UseDelta
ASSUME /\ Scenario \in {"both", "move", "allocation"}
       /\ Fault \in {"none", "prune-e", "lost-poste", "unanchored-progress", "cursor-latest", "stale-final"}
       /\ MaxCrashes \in 0..2
       /\ UseDelta \in BOOLEAN
A == 1
B == 2
X == 3
V == 4
D == 5
N == 6
Objects == 1..6
Commits == 0..3
Records == Objects \X Commits
MaxBegins == 4
BirthCut == 6
InitialObjects == {A,B,X,D}
Slots(o) == IF o = A THEN 2 ELSE IF o \in {B,V,N} THEN 1 ELSE 0
Writes(k,c) == IF c = 0 THEN InitialObjects
  ELSE IF k = "allocation" THEN CASE c = 1 -> {V} [] c = 2 -> {N} [] OTHER -> {A}
  ELSE IF c = 1 THEN {A,B} ELSE IF c = 2 THEN {A} ELSE {B}
Refs(k,c) == {<<o,c>> : o \in Writes(k,c)}
Private(k,c) == IF N \in Writes(k,c) THEN {} ELSE {<<N,c>>}
\* Immutable candidate bodies. Raw storage alone never makes one committed.
Body(k,o,c) == [edges |->
  IF o = A THEN IF c = 0 \/ k = "allocation" THEN <<0,X>> ELSE <<0,0>>
  ELSE IF o = B /\ k = "move" /\ c > 0 THEN <<X,0>>
  ELSE IF o = V THEN <<X,0>> ELSE IF o = N THEN <<V,0>> ELSE <<0,0>>,
  payload |-> c]
MaxOf(xs) == CHOOSE c \in xs : \A j \in xs : j <= c
Select(k,log,cut,o) == LET cs == {c \in log : c <= cut /\ o \in Writes(k,c)}
  IN IF cs = {} THEN -1 ELSE MaxOf(cs)
Selected(k,log,cut,ids) == {<<o,Select(k,log,cut,o)>> : o \in ids}
Allocated(k,log) == UNION {Writes(k,c) : c \in log}
Post(k,log,e) == UNION {Writes(k,c) : c \in {j \in log : j > e}}
Expand(k,log,cut,r) == r \cup UNION {
  {Body(k,o,Select(k,log,cut,o)).edges[i] : i \in 1..Slots(o)} \ {0} : o \in r}
Reach(k,log,cut,r) == Expand(k,log,cut,Expand(k,log,cut,Expand(k,log,cut,
  Expand(k,log,cut,Expand(k,log,cut,Expand(k,log,cut,r))))))
EmptyCheckpoint == [marked |-> {}, scanned |-> {}, cursor |-> [o \in Objects |-> 0],
  binding |-> [o \in Objects |-> -1], serial |-> 0]

VARIABLE s
vars == <<s>>
Init == \E k \in (IF Scenario = "both" THEN {"move","allocation"} ELSE {Scenario}) :
  s = [kind |-> k, log |-> {0}, bodies |-> Refs(k,0), manifests |-> {0}, certs |-> {0}, layouts |-> {0},
    runtime |-> {A}, persistent |-> {A,B}, bridge |-> IF k = "allocation" THEN {X} ELSE {},
    tx |-> "idle", candidate |-> 0, private |-> {}, begins |-> 0, aborts |-> 0, visible |-> 0,
    phase |-> "new", ctx |-> [valid |-> FALSE, cut |-> 0, roots |-> {}],
    e |-> 0, eroots |-> {}, cp |-> EmptyCheckpoint, work |-> EmptyCheckpoint,
    request |-> FALSE, closed |-> TRUE, post |-> {}, released |-> FALSE,
    finalCut |-> 0, finalKeep |-> {}, finalRefs |-> {}, authority |-> FALSE,
    authCut |-> 0, authKeep |-> {}, authRefs |-> {}, freed |-> {}, done |-> FALSE,
    crashes |-> 0, recovered |-> 0, badERead |-> FALSE, badCurrentRead |-> FALSE,
    badRecoveredSource |-> FALSE,
    badBinding |-> FALSE, abortedPrepared |-> FALSE, lostBeforeVisibility |-> FALSE,
    lateWriter |-> FALSE, restartedTxn |-> FALSE, event |-> "Init"]

Latest == MaxOf(s.log)
CurrentIds == Allocated(s.kind,s.log)
\* Independent index-difference characterization. No logical deletion/reuse,
\* monotonically increasing semantic versions, and version-preserving GC copies.
CurrentDelta == {o \in CurrentIds : Select(s.kind,s.log,Latest,o) # Select(s.kind,s.log,s.e,o)}
EffectivePost == IF UseDelta THEN CurrentDelta ELSE s.post
CurrentRoots == s.runtime \cup s.persistent \cup s.bridge
CurrentReachable == Reach(s.kind,s.log,Latest,CurrentRoots)
Available(r) == r \in s.bodies /\ r[2] \in s.manifests /\ r[2] \in s.certs /\ r[2] \in s.layouts
EIds == Allocated(s.kind,{c \in s.log : c <= s.e})
ERefs == Selected(s.kind,s.log,s.e,EIds)
CurrentRefs == Selected(s.kind,s.log,Latest,IF s.authority THEN s.authKeep ELSE CurrentIds)
MarkComplete == s.cp.marked = s.cp.scanned
Inactive == s.tx = "idle"

Capture == /\ s.phase = "new" /\ Inactive
  /\ s' = [s EXCEPT !.e = Latest, !.eroots = CurrentRoots, !.phase = "context-prepared", !.event = "Capture"]
PersistContext == /\ s.phase = "context-prepared" /\ Inactive
  /\ LET cp == [EmptyCheckpoint EXCEPT !.marked = s.eroots]
     IN s' = [s EXCEPT !.ctx = [valid |-> TRUE, cut |-> s.e, roots |-> s.eroots],
       !.cp = cp, !.work = cp, !.closed = FALSE, !.phase = "mark", !.event = "PersistContext"]
\* Deliberate fault: durable cursor progress may outlive an unanchored view.
OpenUnanchored == /\ Fault = "unanchored-progress" /\ s.phase = "context-prepared" /\ Inactive
  /\ LET cp == [EmptyCheckpoint EXCEPT !.marked = s.eroots]
     IN s' = [s EXCEPT !.cp = cp, !.work = cp, !.closed = FALSE, !.phase = "mark", !.event = "OpenUnanchored"]

\* One active interval abstracts an entire mutator call returning to the host.
\* The latch gates new host calls, NOT nested begins in a running Wasm frame.
\* It is callable while that interval owns OneStore, but GC waits for return.
RequestGC == /\ s.phase = "mark" /\ ~s.request /\ ~MarkComplete
  /\ s' = [s EXCEPT !.request = TRUE, !.event = "RequestGC"]
Begin == /\ Inactive /\ s.phase = "mark" /\ ~s.closed /\ ~s.request /\ ~MarkComplete
  /\ s.begins < MaxBegins /\ Latest < 3
  /\ s' = [s EXCEPT !.tx = "begun", !.candidate = Latest + 1, !.begins = @ + 1,
    !.restartedTxn = (s.recovered > 0), !.event = "Begin"]
Candidate == /\ s.tx = "begun"
  /\ s' = [s EXCEPT !.tx = "private", !.private = Private(s.kind,s.candidate),
    !.badCurrentRead = (@ \/ \E o \in (IF s.kind = "allocation" /\ s.candidate = 2 THEN {V} ELSE {A}) :
      ~Available(<<o,Select(s.kind,s.log,Latest,o)>>)), !.event = "Candidate"]
PrepareBodies == /\ s.tx = "private"
  /\ s' = [s EXCEPT !.bodies = @ \cup Refs(s.kind,s.candidate) \cup s.private,
    !.tx = "bodies", !.event = "PrepareBodies"]
PrepareEvidence == /\ s.tx = "bodies"
  /\ s' = [s EXCEPT !.manifests = @ \cup {s.candidate}, !.certs = @ \cup {s.candidate},
    !.layouts = @ \cup {s.candidate}, !.tx = "evidence", !.event = "PrepareEvidence"]
DurableCommit == /\ s.tx = "evidence"
  /\ \A r \in Refs(s.kind,s.candidate) : Available(r)
  /\ s' = [s EXCEPT !.log = @ \cup {s.candidate}, !.tx = "committed",
    !.persistent = IF s.kind = "allocation" /\ s.candidate \in {1,2}
       THEN @ \cup Writes(s.kind,s.candidate) ELSE @,
    !.lateWriter = (@ \/ s.restartedTxn), !.event = "DurableCommit"]
PublishVisibility == /\ s.tx = "committed"
  /\ s' = [s EXCEPT !.visible = Latest, !.post = Post(s.kind,s.log,s.e),
    !.tx = "visible", !.event = "PublishVisibility"]
Ack == /\ s.tx = "visible"
  /\ s' = [s EXCEPT !.tx = "idle", !.private = {}, !.event = "Ack"]
Abort == /\ s.tx \in {"private","bodies","evidence"} /\ s.aborts < 1
  /\ s' = [s EXCEPT !.tx = "idle", !.private = {}, !.aborts = @ + 1,
    !.abortedPrepared = (@ \/ s.tx \in {"bodies","evidence"}), !.event = "Abort"]
TxProgress == Candidate \/ PrepareBodies \/ PrepareEvidence \/ DurableCommit \/ PublishVisibility \/ Ack \/ Abort

Scan(o) == /\ Inactive /\ s.phase = "mark" /\ s.request /\ o \in s.cp.marked \ s.cp.scanned
  /\ LET bound == IF s.cp.binding[o] = -1 THEN Select(s.kind,s.log,s.e,o) ELSE s.cp.binding[o]
         used == IF Fault = "cursor-latest" /\ s.cp.binding[o] # -1 THEN Select(s.kind,s.log,Latest,o) ELSE bound
         i == s.cp.cursor[o] + 1
         target == IF Slots(o) = 0 THEN 0 ELSE Body(s.kind,o,used).edges[i]
         last == Slots(o) = 0 \/ i = Slots(o)
         w == [s.cp EXCEPT !.marked = @ \cup ({target} \ {0}),
           !.scanned = IF last THEN @ \cup {o} ELSE @,
           !.cursor[o] = IF Slots(o) = 0 THEN 0 ELSE i,
           !.binding[o] = bound, !.serial = @ + 1]
     IN s' = [s EXCEPT !.work = w, !.phase = "checkpoint",
       !.badERead = (@ \/ ~Available(<<o,used>>)), !.badBinding = (@ \/ used # bound),
       !.event = CASE o = A /\ i = 1 -> "ScanA1" [] o = A -> "ScanA2"
                    [] o = B -> "ScanB1" [] OTHER -> "ScanLeaf"]
CommitCheckpoint == /\ Inactive /\ s.phase = "checkpoint"
  /\ s' = [s EXCEPT !.cp = s.work, !.phase = "mark", !.request = FALSE, !.event = "CommitCheckpoint"]

\* No writer-count condition: reaching the mark boundary stops further Begin.
CloseAdmission == /\ Inactive /\ s.phase = "mark" /\ MarkComplete
  /\ s' = [s EXCEPT !.closed = TRUE, !.request = TRUE, !.phase = "closed", !.event = "CloseAdmission"]
PrepareFinal == /\ Inactive /\ s.phase = "closed"
  /\ LET keep == s.cp.marked \cup EffectivePost
         refs == {<<o, IF Fault = "stale-final" /\ Select(s.kind,s.log,s.e,o) # -1
           THEN Select(s.kind,s.log,s.e,o) ELSE Select(s.kind,s.log,Latest,o)>> : o \in keep}
     IN s' = [s EXCEPT !.finalCut = Latest, !.finalKeep = keep, !.finalRefs = refs,
       !.phase = "final-prepared", !.event = "PrepareFinal"]
FinalizePublish == /\ Inactive /\ s.phase = "final-prepared"
  /\ s' = [s EXCEPT !.authority = TRUE, !.authCut = s.finalCut, !.authKeep = s.finalKeep,
    !.authRefs = s.finalRefs, !.phase = "final-durable", !.event = "FinalizePublish"]
ReleasePins == /\ Inactive /\ s.phase = "final-durable" /\ ~s.released
  /\ s' = [s EXCEPT !.released = TRUE, !.event = "ReleasePins"]
Reclaim(o) == /\ Inactive /\ s.phase = "final-durable" /\ s.released
  /\ o \in CurrentIds \ (s.authKeep \cup s.freed)
  /\ s' = [s EXCEPT !.freed = @ \cup {o}, !.event = IF o = X THEN "ReclaimX"
    ELSE IF o = V THEN "ReclaimV" ELSE IF o = N THEN "ReclaimN" ELSE "ReclaimD"]
Finish == /\ Inactive /\ s.phase = "final-durable" /\ s.released /\ ~s.done
  /\ CurrentIds \ (s.authKeep \cup s.freed) = {}
  /\ s' = [s EXCEPT !.done = TRUE, !.event = "Finish"]

\* Logical resources, not physical stream positions. All selected current
\* records and selected E records are retained, including unreachable D until
\* authority publication. Intermediate superseded bodies may be removed.
PinE == s.ctx.valid /\ ~s.released /\ Fault # "prune-e"
RequiredBodies == CurrentRefs \cup (IF PinE THEN ERefs ELSE {})
RequiredDeps == {r[2] : r \in RequiredBodies}
Prune == /\ Inactive /\ s.phase \in {"mark","closed","final-prepared","final-durable"}
  /\ (s.bodies \ RequiredBodies # {} \/ s.certs \ RequiredDeps # {} \/ s.layouts \ RequiredDeps # {})
  /\ s' = [s EXCEPT !.bodies = @ \cap RequiredBodies,
    !.certs = @ \cap RequiredDeps, !.layouts = @ \cap RequiredDeps, !.event = "Prune"]

Crash == /\ s.phase # "recovery" /\ ~s.done /\ s.crashes < MaxCrashes
  /\ s' = [s EXCEPT !.tx = "idle", !.private = {}, !.runtime = {}, !.bridge = {},
    !.phase = "recovery", !.closed = TRUE, !.request = TRUE,
    !.work = EmptyCheckpoint, !.finalRefs = {}, !.finalKeep = {},
    !.post = {}, !.visible = 0, !.crashes = @ + 1,
    !.lostBeforeVisibility = (@ \/ (s.tx = "committed" /\ s.visible < Latest)), !.event = "Crash"]
Recover == /\ s.phase = "recovery"
  /\ LET reconstruct == s.ctx.valid
         phase == IF s.authority THEN "final-durable"
           ELSE IF reconstruct THEN "mark" ELSE IF s.cp.serial = 0 THEN "new" ELSE "blocked"
     IN s' = [s EXCEPT !.phase = phase, !.e = IF reconstruct THEN s.ctx.cut ELSE 0,
       !.eroots = IF reconstruct THEN s.ctx.roots ELSE {}, !.work = s.cp,
       !.closed = (s.authority \/ ~reconstruct), !.request = FALSE,
       !.post = IF Fault = "lost-poste" THEN {} ELSE Post(s.kind,s.log,IF reconstruct THEN s.ctx.cut ELSE 0),
       !.badRecoveredSource = (@ \/ (s.cp.cursor[A] = 1 /\ ~s.authority
         /\ ~Available(<<A,s.cp.binding[A]>>))),
       !.visible = Latest, !.recovered = @ + 1, !.event = "Recover"]

GCAdvance == Capture \/ PersistContext \/ OpenUnanchored \/ (\E o \in Objects : Scan(o))
  \/ CommitCheckpoint \/ CloseAdmission \/ PrepareFinal \/ FinalizePublish \/ ReleasePins
  \/ (\E o \in Objects : Reclaim(o)) \/ Finish \/ Recover
Next == GCAdvance \/ RequestGC \/ Begin \/ TxProgress \/ Prune \/ Crash
  \/ ((s.done \/ s.phase = "blocked") /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(RequestGC) /\ WF_vars(TxProgress) /\ WF_vars(GCAdvance)

Checkpoint(c) == /\ c.marked \subseteq Objects /\ c.scanned \subseteq c.marked
  /\ c.cursor \in [Objects -> 0..2] /\ c.binding \in [Objects -> -1..3] /\ c.serial \in 0..7
TypeOK == /\ s.kind \in {"move","allocation"} /\ s.log \subseteq Commits /\ 0 \in s.log
  /\ s.bodies \subseteq Records /\ s.manifests \subseteq Commits /\ s.certs \subseteq Commits /\ s.layouts \subseteq Commits
  /\ s.runtime \subseteq Objects /\ s.persistent \subseteq Objects /\ s.bridge \subseteq Objects
  /\ s.tx \in {"idle","begun","private","bodies","evidence","committed","visible"}
  /\ s.candidate \in Commits /\ s.private \subseteq Records /\ s.begins \in 0..MaxBegins /\ s.aborts \in 0..1
  /\ s.visible \in Commits /\ s.e \in Commits /\ s.eroots \subseteq Objects
  /\ s.phase \in {"new","context-prepared","mark","checkpoint","closed","final-prepared","final-durable","recovery","blocked"}
  /\ s.ctx.valid \in BOOLEAN /\ s.ctx.cut \in Commits /\ s.ctx.roots \subseteq Objects
  /\ Checkpoint(s.cp) /\ Checkpoint(s.work)
  /\ s.request \in BOOLEAN /\ s.closed \in BOOLEAN /\ s.post \subseteq Objects /\ s.released \in BOOLEAN
  /\ s.finalCut \in Commits /\ s.finalKeep \subseteq Objects /\ s.finalRefs \subseteq Records
  /\ s.authority \in BOOLEAN /\ s.authCut \in Commits /\ s.authKeep \subseteq Objects /\ s.authRefs \subseteq Records
  /\ s.freed \subseteq Objects /\ s.done \in BOOLEAN /\ s.crashes \in 0..MaxCrashes /\ s.recovered \in 0..MaxCrashes
  /\ s.badERead \in BOOLEAN /\ s.badCurrentRead \in BOOLEAN /\ s.badBinding \in BOOLEAN
  /\ s.badRecoveredSource \in BOOLEAN
  /\ s.abortedPrepared \in BOOLEAN /\ s.lostBeforeVisibility \in BOOLEAN /\ s.lateWriter \in BOOLEAN /\ s.restartedTxn \in BOOLEAN
EReadAvailable == ~s.badERead
CurrentReadAvailable == ~s.badCurrentRead
CursorVersionBound == ~s.badBinding
SelectedSourcesRetained ==
  /\ \A r \in CurrentRefs : Available(r)
  /\ (s.ctx.valid /\ ~s.released) => \A r \in ERefs : Available(r)
ProtectionReady == (Inactive /\ s.phase \notin {"new","context-prepared","recovery","blocked"}) => EffectivePost = Post(s.kind,s.log,s.e)
DeltaEqualsPublications == CurrentDelta = Post(s.kind,s.log,s.e)
LiveSafety == CurrentReachable \cap s.freed = {}
LatestFinalAuthority == s.authority => s.authRefs = Selected(s.kind,s.log,s.authCut,s.authKeep) /\ s.authCut = Latest
FinalSourcesAvailable == s.authority => \A r \in s.authRefs : Available(r)
PinsThroughPublication == s.released => s.authority
PrivateNotPublished == <<N,1>> \notin UNION {Refs(s.kind,c) : c \in s.log}
ClosedReferenceContainment == s.ctx.valid => CurrentReachable \subseteq Reach(s.kind,s.log,s.ctx.cut,s.ctx.roots) \cup Post(s.kind,s.log,s.ctx.cut)
CheckpointView == s.ctx.valid => s.e = s.ctx.cut /\ s.eroots = s.ctx.roots
ContextAnchorsProgress == s.cp.serial > 0 => s.ctx.valid
CommittedManifestAvailable == s.log \subseteq s.manifests
ETraceComplete == s.authority => Reach(s.kind,s.log,s.e,s.eroots) \subseteq s.cp.marked
PrivateIsolation == s.tx \in {"begun","private","bodies","evidence"} => s.candidate \notin s.log
GCOnlyInactive == s.event \in {"Capture","PersistContext","ScanA1","ScanA2","ScanB1","ScanLeaf",
  "CommitCheckpoint","CloseAdmission","PrepareFinal","FinalizePublish","ReleasePins","Finish"} => Inactive
\* This control checks an actual missing remaining array source after restart,
\* not merely early admission or safely abandoning an uncaptured empty cycle.
RecoveredCursorSource == ~s.badRecoveredSource
EventuallyComplete == <>s.done
EventuallyReclaimed == <>(D \in s.freed)
NoLifecycleWitness == ~(s.kind = "allocation" /\ s.done /\ s.abortedPrepared
  /\ s.lostBeforeVisibility /\ s.lateWriter /\ {1,2} \subseteq s.log
  /\ s.begins < MaxBegins /\ Latest < 3 /\ V \in s.authKeep /\ N \in s.authKeep /\ D \in s.freed)
NoEarlyCloseWitness == ~(s.done /\ s.begins = 0 /\ s.log = {0} /\ D \in s.freed)
NoIntermediatePruneWitness == ~(s.kind = "move" /\ s.phase = "mark" /\ s.ctx.valid
  /\ s.cp.cursor[A] = 1 /\ 2 \in s.log /\ <<A,1>> \notin s.bodies
  /\ Available(<<A,0>>) /\ Available(<<A,2>>))
=============================================================================
