----------------------- MODULE IncrementalDirectory -----------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Fault, MaxCrashes
ASSUME /\ MaxCrashes \in 0..2
       /\ Fault \in {"none", "early-shared-delete", "early-publish",
                      "drop-cut", "late-cut", "drop-tail", "drop-pending",
                      "reuse-live", "retry-stale-root", "partial-capture"}

\* Stable sparse IDs; 0 denotes absence, positive values logical versions.
Keys == {1, 7, 100}
Snapshot(t) == [k \in Keys |->
  CASE k = 1 -> IF t = 0 THEN 1 ELSE 2
    [] k = 7 -> IF t = 2 THEN 1 ELSE 0
    [] OTHER -> IF t = 4 THEN 2 ELSE 1]
\* Range [1, 100) changes; [100, infinity) and its index remain shared.
\* References carry BOTH physical slot and incarnation. Build attempt is part
\* of immutable page identity, independently of checkpoint epoch.
Attempts == 0..(MaxCrashes + 2)
Ref(kind, g, a) == <<kind * 100 + g * 10 + a, 1>>
SharedLeaf == Ref(1, 0, 0)
SharedIndex == Ref(2, 0, 0)
Shared == {SharedLeaf, SharedIndex}
Root(g, a) == Ref(3, g, a)
Cut(g, a) == Ref(4, g, a)
Leaf(g, a) == Ref(5, g, a)
Index(g, a) == Ref(6, g, a)
NewPages(g, a) == {Root(g,a), Cut(g,a), Leaf(g,a), Index(g,a)}
Deps(h) == Shared \cup NewPages(h[1], h[2])
AllRefs == UNION {Deps(<<g,a>>) : g \in 0..3, a \in Attempts}
Slots == {r[1] : r \in AllRefs}
NoHead == <<0, 0>>

VARIABLES head, localHead, tx, log, durable, incarnations, build,
          attempt, phase, previous, attempted, rootCut, aborted, rejected,
          crashes, observed, reused, image, captured
vars == <<head, localHead, tx, log, durable, incarnations, build,
          attempt, phase, previous, attempted, rootCut, aborted, rejected,
          crashes, observed, reused, image, captured>>

Init == /\ head = NoHead /\ localHead = NoHead /\ tx = 0 /\ log = {}
        /\ durable = Deps(NoHead)
        /\ incarnations = [s \in Slots |-> 1]
        /\ build = 0 /\ attempt = 0 /\ phase = "idle"
        /\ previous = NoHead /\ attempted = NoHead /\ rootCut = 0
        /\ aborted = FALSE /\ rejected = FALSE /\ crashes = 0
        /\ observed = Snapshot(0) /\ reused = FALSE
        /\ image = Snapshot(0) /\ captured = Snapshot(0)

Available(r) == r \in durable /\ incarnations[r[1]] = r[2]
Authority == Deps(head)
Pending == IF build = 0 THEN {} ELSE Deps(<<build, attempt>>)
Protected == Authority \cup Pending
\* Child-before-parent order is checked separately from root publication.
Children(p, h) ==
  CASE p = SharedIndex -> {SharedLeaf}
    [] p = Index(h[1],h[2]) -> {Leaf(h[1],h[2])}
    [] p = Root(h[1],h[2]) -> {SharedIndex, Index(h[1],h[2])}
    [] OTHER -> {}

Commit ==
  /\ phase = "idle" /\ tx < 4 /\ tx = head[1]
  /\ tx' = tx + 1 /\ log' = log \cup {tx + 1}
  /\ UNCHANGED <<head, localHead, durable, incarnations, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, reused, image, captured>>

Capture ==
  /\ phase = "idle" /\ head[1] < 3 /\ tx = head[1] + 1
  /\ build' = tx /\ phase' = "building"
  /\ rootCut' = IF Fault = "late-cut" THEN tx + 1 ELSE tx
  /\ captured' = IF Fault = "partial-capture"
                  THEN [Snapshot(tx) EXCEPT ![1] = 0] ELSE Snapshot(tx)
  /\ UNCHANGED <<head, localHead, tx, log, durable, incarnations, attempt,
                 previous, attempted, aborted, rejected, crashes, observed, reused, image>>

WritePage ==
  /\ phase = "building"
  /\ \E p \in Pending \ durable :
       /\ Children(p, <<build,attempt>>) \subseteq durable
       /\ durable' = durable \cup {p}
  /\ UNCHANGED <<head, localHead, tx, log, incarnations, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, reused, image, captured>>

\* At most one injected construction abort across the finite workload.
\* Retry stays at the same checkpoint epoch but burns the page-attempt ID.
Abort ==
  /\ phase = "building" /\ ~aborted
  /\ aborted' = TRUE /\ attempt' = attempt + 1 /\ build' = 0 /\ phase' = "idle"
  /\ UNCHANGED <<head, localHead, tx, log, durable, incarnations,
                 previous, attempted, rootCut, rejected, crashes, observed, reused, image, captured>>

Submit ==
  /\ phase = "building"
  /\ Pending \subseteq durable \/ Fault = "early-publish"
  /\ \E committed \in BOOLEAN :
       /\ committed \/ ~rejected
       /\ previous' = head /\ attempted' = <<build,attempt>>
       /\ head' = IF ~committed THEN head
                   ELSE IF Fault = "retry-stale-root" /\ attempt > 0
                        THEN <<build,0>> ELSE <<build,attempt>>
       /\ rejected' = (rejected \/ ~committed)
       /\ image' = IF committed THEN captured ELSE image
  /\ phase' = "uncertain"
  /\ UNCHANGED <<localHead, tx, log, durable, incarnations, build, attempt,
                 rootCut, aborted, crashes, observed, reused, captured>>

\* An acknowledgement, error reconciliation, and lost acknowledgement all
\* resolve using the exact durable previous/attempted identities.
Resolve ==
  /\ phase = "uncertain" /\ localHead' = head
  /\ build' = 0 /\ phase' = "idle"
  /\ attempt' = IF head = previous THEN attempt + 1 ELSE attempt
  /\ UNCHANGED <<head, tx, log, durable, incarnations, previous,
                 attempted, rootCut, aborted, rejected, crashes, observed, reused, image, captured>>

Crash ==
  /\ phase # "recovery" /\ crashes < MaxCrashes
  /\ phase' = "recovery" /\ crashes' = crashes + 1
  /\ build' = 0
  /\ attempt' = IF build > head[1] THEN attempt + 1 ELSE attempt
  /\ UNCHANGED <<head, localHead, tx, log, durable, incarnations,
                 previous, attempted, rootCut, aborted, rejected, observed, reused, image, captured>>

\* Replay is semantic, not just a boolean "tail exists" observation.
\* A checkpoint captures g commits; exact covered boundaries skip <= g.
Apply(base, t) == [k \in Keys |->
  CASE t = 1 /\ k = 1 -> 2
    [] t = 2 /\ k = 7 -> 1
    [] t = 3 /\ k = 7 -> 0
    [] t = 4 /\ k = 100 -> 2
    [] OTHER -> base[k]]
RECURSIVE Replay(_, _, _)
Replay(base, start, stop) ==
  IF start > stop THEN base
  ELSE Replay(IF start \in log THEN Apply(base,start) ELSE base, start+1, stop)
Covered == IF Fault = "late-cut" /\ head[1] > 0
           THEN head[1] + 1 ELSE head[1]
Recovered == Replay(image, Covered + 1, tx)
Recover ==
  /\ phase = "recovery" /\ observed' = Recovered
  /\ localHead' = head /\ phase' = "idle"
  /\ UNCHANGED <<head, tx, log, durable, incarnations, build, attempt,
                 previous, attempted, rootCut, aborted, rejected, crashes, reused, image, captured>>

Retire ==
  /\ phase = "idle" \/ phase = "building"
  /\ LET obsolete == durable \ Protected
     IN /\ obsolete # {}
        /\ \E p \in obsolete :
             /\ \A q \in obsolete : p[1] <= q[1]
             /\ durable' = durable \ {p}
  /\ UNCHANGED <<head, localHead, tx, log, incarnations, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, reused, image, captured>>
Trim ==
  /\ \E t \in log :
       /\ t <= head[1] \/ Fault = "drop-tail"
       /\ log' = log \ {t}
  /\ UNCHANGED <<head, localHead, tx, durable, incarnations, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, reused, image, captured>>

BadDelete ==
  /\ \E p \in durable :
       /\ (Fault = "early-shared-delete" /\ head[1] > 0 /\ p \in Shared)
          \/ (Fault = "drop-cut" /\ p = Cut(head[1],head[2]))
          \/ (Fault = "drop-pending" /\ p \in Pending \ Authority)
       /\ durable' = durable \ {p}
  /\ UNCHANGED <<head, localHead, tx, log, incarnations, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, reused, image, captured>>

\* Reuse only an absent slot, and never one named by either authoritative or
\* pending references. Incarnation cannot wrap in this finite experiment.
Reuse ==
  /\ \E r \in {Root(0,0)} :
       /\ incarnations[r[1]] = 1
       /\ (r \notin durable /\ r \notin Protected) \/ Fault = "reuse-live"
       /\ incarnations' = [incarnations EXCEPT ![r[1]] = 2]
  /\ reused' = TRUE
  /\ UNCHANGED <<head, localHead, tx, log, durable, build, attempt,
                 phase, previous, attempted, rootCut, aborted, rejected,
                 crashes, observed, image, captured>>

Next == Commit \/ Capture \/ WritePage \/ Abort \/ Submit \/ Resolve
     \/ Crash \/ Recover \/ Retire \/ Trim \/ BadDelete \/ Reuse
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Commit) /\ WF_vars(Capture) /\ WF_vars(WritePage)
  /\ WF_vars(Submit) /\ WF_vars(Resolve) /\ WF_vars(Recover)
  /\ WF_vars(Retire) /\ WF_vars(Trim)

TypeOK == /\ head \in ((0..3) \X Attempts) /\ localHead \in ((0..3) \X Attempts)
  /\ tx \in 0..4 /\ log \subseteq 1..tx /\ durable \subseteq AllRefs
  /\ incarnations \in [Slots -> 1..2] /\ build \in 0..3
  /\ attempt \in Attempts /\ phase \in {"idle","building","uncertain","recovery"}
  /\ previous \in ((0..3) \X Attempts) /\ attempted \in ((0..3) \X Attempts)
  /\ rootCut \in 0..4 /\ aborted \in BOOLEAN /\ rejected \in BOOLEAN
  /\ crashes \in 0..MaxCrashes /\ observed \in [Keys -> 0..2]
  /\ reused \in BOOLEAN
  /\ image \in [Keys -> 0..2] /\ captured \in [Keys -> 0..2]
SharedDependenciesDurable == Shared \subseteq durable
CheckpointDependenciesDurable == Authority \subseteq durable
CutDependencyDurable == Cut(head[1],head[2]) \in durable
PendingDependenciesDurable ==
  phase = "building" => \A p \in Pending \cap durable :
    Children(p,<<build,attempt>>) \subseteq durable
GenerationSafe == \A r \in Protected : incarnations[r[1]] = r[2]
PublicationAttemptExact == phase = "uncertain" => head \in {previous,attempted}
ExactSnapshotCut == phase = "building" => rootCut = build
CompleteSnapshot == image = Snapshot(head[1])
TailRetained == (head[1]+1..tx) \subseteq log
RecoveryExact == Recovered = Snapshot(tx)
\* Observed is historical: compare at the instant Recover executes, via the
\* action property below, rather than against later commits.
RecoveryStepExact == [][Recover => observed' = Snapshot(tx)]_vars
EventuallyComplete == <>(head[1] = 3 /\ tx = 4 /\ localHead = head)
EventuallyRetired == <>(head[1] = 3 /\ durable = Authority /\ log = {4})
NoThreeSharedGenerations == head[1] < 3
NoSameEpochRetry == ~(head[1] > 0 /\ head[2] > 0 /\ aborted)
NoRejectedPublish == ~rejected
NoRetiredSlotReuse == ~reused
NoRecoveredTail == ~(head[1] = 3 /\ tx = 4 /\ observed = Snapshot(4))
=============================================================================
