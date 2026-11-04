-------------------------- MODULE InterleavedView --------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Scenario, Fault, MaxCrashes, CrashScope
ASSUME /\ Scenario \in {"all", "move", "handoff", "promotion"}
       /\ Fault \in {"none", "latest", "birth-only", "stale-copy", "split-checkpoint", "lost-poste"}
       /\ MaxCrashes \in 0..2
       /\ CrashScope \in {"worker", "process"}
       /\ (Fault = "lost-poste" => CrashScope = "process")

A == 1
B == 2
X == 3
V == 4
D == 5
Objects == 1..5
AllocatedE == {A, B, X, D}
BirthFrontier == 6 \* Next-ID cut, strictly above every allocated E ID.
Body(n, v, p) == [next |-> n, version |-> v, payload |-> p]
InitialGraph(k) == [o \in Objects |->
  Body(IF o = A /\ k # "handoff" THEN X ELSE 0,
       IF o = V THEN 0 ELSE 1, 0)]
InitialHost(k) == IF k = "handoff" THEN {X} ELSE {}
InitialBridge(k) == IF k = "promotion" THEN {X} ELSE {}
Expand(g, r) == r \cup ({g[o].next : o \in r} \ {0})
\* Independent bounded transitive closure, used only by specifications.
Reach(g, r) == Expand(g, Expand(g, Expand(g, Expand(g, Expand(g, r)))))
InitialRoots(k) == {A, B} \cup InitialHost(k) \cup InitialBridge(k)
EmptyContext(k) == [epoch |-> 0, graph |-> InitialGraph(k), roots |-> {},
  frontier |-> BirthFrontier, marked |-> {}, scanned |-> {}, seq |-> 0,
  finalized |-> FALSE]

VARIABLE s
vars == <<s>>
Init == \E k \in (IF Scenario = "all" THEN {"move", "handoff", "promotion"}
                  ELSE {Scenario}) :
  s = [kind |-> k, app |-> InitialGraph(k), visible |-> InitialGraph(k),
    runtime |-> {A}, persistent |-> {B}, host |-> InitialHost(k),
    bridge |-> InitialBridge(k), allocated |-> AllocatedE,
    published |-> {}, admitted |-> {}, step |-> 0,
    d |-> EmptyContext(k), w |-> EmptyContext(k), journal |-> EmptyContext(k),
    mode |-> "capture", crashes |-> 0, recovered |-> 0, lostReply |-> FALSE,
    recoveredSplit |-> FALSE,
    abandoned |-> FALSE,
    atCrash |-> [step |-> 0, app |-> InitialGraph(k), persistent |-> {B}, published |-> {}],
    keep |-> {}, freed |-> {}, done |-> FALSE, readDone |-> FALSE,
    event |-> "Init"]

\* Exclusive E cut: no active transaction/frame. Host roots and persistent
\* targets of rooted volatile bridges are explicitly registered here.
Capture ==
  /\ s.mode = "capture"
  /\ LET roots == s.runtime \cup s.persistent \cup s.host \cup s.bridge
         ctx == [s.d EXCEPT !.epoch = 1, !.graph = s.app, !.roots = roots,
                   !.marked = roots]
     IN s' = [s EXCEPT !.d = ctx, !.w = ctx, !.journal = ctx,
               !.mode = "ready", !.event = "Capture"]

CanWrite == s.mode \notin {"capture", "recovery"} /\ ~s.d.finalized /\ ~s.abandoned

\* An ordinary transaction moves the only edge to X. Publication facts record
\* the two changed IDs, NOT the current live closure or X's read accesses.
MoveCommit ==
  /\ CanWrite /\ s.step = 0 /\ s.kind # "handoff"
  /\ LET g == [s.app EXCEPT ![A] = Body(0, 2, 1), ![B] = Body(X, 2, 0)]
     IN s' = [s EXCEPT !.app = g, !.visible = g,
       !.published = @ \cup {A, B}, !.step = 1, !.event = "MoveCommit"]

\* Existing valid host handle: a root-admission fact and the persistent root
\* become visible atomically. X is in captured host roots, not PostE.
AdmitHostRoot ==
  /\ CanWrite /\ s.kind = "handoff" /\ s.step = 0
  /\ X \in s.host
  /\ s' = [s EXCEPT !.persistent = @ \cup {X}, !.admitted = @ \cup {X},
       !.step = 1, !.event = "AdmitHostRoot"]
ReleaseHost ==
  /\ CanWrite /\ s.kind = "handoff" /\ s.step = 1
  /\ X \in s.persistent /\ X \in s.admitted
  /\ s' = [s EXCEPT !.host = @ \ {X}, !.step = 2, !.event = "ReleaseHost"]

\* V is a previously volatile object. Its persistent target X was registered
\* as a bridge target at E. First persistence uses V=4 < next-ID cut 6.
Promote ==
  /\ CanWrite /\ s.kind = "promotion" /\ s.step = 1
  /\ LET g == [s.app EXCEPT ![V] = Body(X, 1, 0)]
     IN s' = [s EXCEPT !.app = g, !.visible = g,
       !.allocated = @ \cup {V}, !.published = @ \cup {V},
       !.host = @ \cup {V}, !.bridge = {}, !.step = 2, !.event = "Promote"]
AdmitPromotedRoot ==
  /\ CanWrite /\ s.kind = "promotion" /\ s.step = 2 /\ V \in s.host
  /\ s' = [s EXCEPT !.persistent = @ \cup {V}, !.admitted = @ \cup {V},
       !.host = @ \ {V}, !.step = 3, !.event = "AdmitPromotedRoot"]

PayloadCommit ==
  /\ CanWrite
  /\ ((s.kind = "move" /\ s.step \in {1, 2})
       \/ (s.kind = "handoff" /\ s.step = 2))
  /\ LET g == [s.app EXCEPT ![A].version = @ + 1, ![A].payload = @ + 1]
     IN s' = [s EXCEPT !.app = g, !.visible = g,
       !.published = @ \cup {A}, !.step = @ + 1, !.event = "PayloadCommit"]
Application == MoveCommit \/ AdmitHostRoot \/ ReleaseHost \/ Promote
               \/ AdmitPromotedRoot \/ PayloadCommit

\* A nonescaping typed read from an already reachable object has no GC side
\* effect. readDone is witness instrumentation; there is no universal read log.
Read ==
  /\ CanWrite /\ ~s.readDone
  /\ X \in Reach(s.app, s.runtime \cup s.persistent \cup s.host \cup s.bridge)
  /\ s' = [s EXCEPT !.readDone = TRUE, !.event = "Read"]

Scan(o) ==
  /\ s.mode = "ready" /\ ~s.d.finalized
  /\ o \in s.w.marked \ s.w.scanned
  /\ LET g == IF Fault = "latest" THEN s.app ELSE s.d.graph
         targets == {g[o].next} \ {0}
     IN s' = [s EXCEPT
       !.w.marked = @ \cup targets, !.w.scanned = @ \cup {o},
       !.w.seq = s.d.seq + 1, !.mode = "prepared",
       !.event = CASE o = A -> "ScanA" [] o = B -> "ScanB"
                    [] o = X -> "ScanX" [] OTHER -> "ScanOther"]
CommitBatch ==
  /\ s.mode = "prepared"
  /\ LET batch == IF Fault = "split-checkpoint"
                  THEN [s.w EXCEPT !.marked = s.d.marked] ELSE s.w
     IN s' = [s EXCEPT !.d = batch, !.journal = s.w,
               !.mode = "committed", !.event = "CommitBatch"]
Ack ==
  /\ s.mode = "committed"
  /\ s' = [s EXCEPT !.w = s.d, !.mode = "ready", !.event = "Ack"]

\* Crashes occur only before/after a batch commit. Worker crashes retain all
\* root obligations. Process crashes discard volatile roots and abandon writers,
\* but retain application commits, persistent roots, PostE and the E checkpoint.
\* A prepared batch is discarded; a committed batch can lose its reply.
\* atCrash is specification history, not an additional persisted record.
Crash ==
  /\ s.mode \in {"prepared", "committed"} /\ s.crashes < MaxCrashes
  /\ s' = [s EXCEPT !.w.marked = {}, !.w.scanned = {},
       !.crashes = @ + 1, !.mode = "recovery",
       !.lostReply = (@ \/ s.mode = "committed"),
       !.runtime = IF CrashScope = "process" THEN {} ELSE @,
       !.host = IF CrashScope = "process" THEN {} ELSE @,
       !.bridge = IF CrashScope = "process" THEN {} ELSE @,
       !.abandoned = (@ \/ CrashScope = "process"),
       !.atCrash = IF CrashScope = "process"
         THEN [step |-> s.step, app |-> s.app, persistent |-> s.persistent, published |-> s.published]
         ELSE @,
       !.published = IF Fault = "lost-poste" THEN {} ELSE @,
       !.event = IF CrashScope = "process" THEN "ProcessCrash" ELSE "Crash"]
Recover ==
  /\ s.mode = "recovery"
  /\ s' = [s EXCEPT !.w = s.d, !.mode = "ready",
       !.recovered = @ + 1, !.recoveredSplit = (@ \/ s.d # s.journal),
       !.event = "Recover"]

Protected == IF Fault = "birth-only"
             THEN {o \in s.published : o \in AllocatedE \/ o >= s.d.frontier}
             ELSE s.published
Finalize ==
  /\ s.mode = "ready" /\ ~s.d.finalized /\ (s.step = 3 \/ s.abandoned)
  /\ s.d.marked \ s.d.scanned = {}
  /\ LET keep == s.d.marked \cup Protected
         winners == [o \in Objects |->
           IF o \in keep /\ o \in AllocatedE
              /\ (Fault = "stale-copy" \/ s.app[o].version = s.d.graph[o].version)
           THEN s.d.graph[o] ELSE s.visible[o]]
     IN s' = [s EXCEPT !.keep = keep, !.visible = winners,
       !.d.finalized = TRUE, !.w.finalized = TRUE, !.journal.finalized = TRUE,
       !.event = "Finalize"]
Sweep(o) ==
  /\ s.mode = "ready" /\ s.d.finalized
  /\ o \in s.allocated \ (s.keep \cup s.freed)
  /\ s' = [s EXCEPT !.freed = @ \cup {o},
       !.event = CASE o = X -> "SweepX" [] o = V -> "SweepV"
                    [] o = D -> "SweepD" [] OTHER -> "SweepOther"]
Finish ==
  /\ s.mode = "ready" /\ s.d.finalized /\ ~s.done
  /\ s.allocated \ (s.keep \cup s.freed) = {}
  /\ s' = [s EXCEPT !.done = TRUE, !.event = "Finish"]
GC == Capture \/ (\E o \in Objects : Scan(o)) \/ CommitBatch \/ Ack
      \/ Recover \/ Finalize \/ (\E o \in Objects : Sweep(o)) \/ Finish
Next == GC \/ Application \/ Read \/ Crash \/ (s.done /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(GC) /\ WF_vars(Application)

Bodies == [Objects -> [next : 0..5, version : 0..4, payload : 0..3]]
Context(c) == /\ c.epoch \in 0..1 /\ c.graph \in Bodies
  /\ c.roots \subseteq Objects /\ c.frontier = BirthFrontier
  /\ c.marked \subseteq Objects /\ c.scanned \subseteq Objects
  /\ c.seq \in 0..5 /\ c.finalized \in BOOLEAN
TypeOK == /\ s.kind \in {"move", "handoff", "promotion"}
  /\ s.app \in Bodies /\ s.visible \in Bodies
  /\ s.runtime \subseteq Objects /\ s.persistent \subseteq Objects
  /\ s.host \subseteq Objects /\ s.bridge \subseteq Objects
  /\ s.allocated \subseteq Objects /\ s.published \subseteq Objects
  /\ s.admitted \subseteq Objects /\ s.step \in 0..3
  /\ Context(s.d) /\ Context(s.w) /\ Context(s.journal)
  /\ s.mode \in {"capture", "ready", "prepared", "committed", "recovery"}
  /\ s.crashes \in 0..MaxCrashes /\ s.recovered \in 0..MaxCrashes
  /\ s.lostReply \in BOOLEAN /\ s.recoveredSplit \in BOOLEAN /\ s.keep \subseteq Objects
  /\ s.abandoned \in BOOLEAN /\ s.atCrash.step \in 0..3 /\ s.atCrash.app \in Bodies
  /\ s.atCrash.persistent \subseteq Objects /\ s.atCrash.published \subseteq Objects
  /\ s.freed \subseteq Objects /\ s.done \in BOOLEAN /\ s.readDone \in BOOLEAN
BaseLive == Reach(s.d.graph, s.d.roots)
CurrentReachable == Reach(s.app, s.runtime \cup s.persistent \cup s.host \cup s.bridge)
ClosedReferenceContainment == s.d.epoch = 1 => CurrentReachable \subseteq BaseLive \cup s.published
CapturedRootClasses == s.d.epoch = 1 => s.d.roots = InitialRoots(s.kind)
ContextStable == s.d.epoch = 1 => s.d.graph = InitialGraph(s.kind)
CheckpointClosure == /\ s.d.scanned \subseteq s.d.marked
  /\ \A o \in s.d.scanned : {s.d.graph[o].next} \ {0} \subseteq s.d.marked
CommittedRecovery == /\ s.d = s.journal
  /\ s.mode = "ready" => s.w = s.d
TraceComplete == s.d.finalized => BaseLive \subseteq s.d.marked
LiveSafety == CurrentReachable \cap s.freed = {}
RecoveredLiveSafety == s.recoveredSplit => LiveSafety
NoStaleOverwrite == \A o \in s.allocated \ s.freed : s.visible[o] = s.app[o]
RootAdmissionOrigin == s.admitted \subseteq BaseLive \cup s.published
ProcessRootsCleared == s.abandoned => s.runtime = {} /\ s.host = {} /\ s.bridge = {}
ProcessDurableState == s.abandoned =>
  /\ s.step = s.atCrash.step /\ s.app = s.atCrash.app
  /\ s.persistent = s.atCrash.persistent /\ s.published = s.atCrash.published
EventuallyTerminates == <>s.done
\* One-cycle reclamation of definitely dead D, not all floating garbage.
EventuallyReclaims == <>(D \in s.freed)
NoPromotionWitness == ~(s.kind = "promotion" /\ s.done /\ s.readDone
  /\ s.crashes = 2 /\ s.recovered = 2 /\ s.lostReply
  /\ V \in s.published /\ V < s.d.frontier /\ V \in s.admitted
  /\ V \in s.keep /\ X \in s.d.marked /\ s.host = {} /\ D \in s.freed)
NoHostWitness == ~(s.kind = "handoff" /\ s.done /\ s.readDone
  /\ s.recovered = 1 /\ s.lostReply /\ X \in s.d.roots
  /\ X \in s.admitted /\ X \notin s.published /\ X \in s.keep
  /\ s.host = {} /\ D \in s.freed)
=============================================================================
