-------------------------- MODULE CompletedEHandoff --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, Budget, Source, EItems
(* IDs stand for identities, not payload versions. Version delta is derived by
   the existing F inventory. Ref abstracts the WHOLE GcPageRef plus attachment
   incarnation; same epoch/count is deliberately insufficient. *)
Ids == 1..5
E == EItems
Ref == <<1,1,1>>
OtherRef == <<1,1,2>>
OtherStore == <<2,1,1>>
UnionRef == <<1,1,3>>
Min(xs) == CHOOSE x \in xs : \A y \in xs : x <= y
Max(xs) == CHOOSE x \in xs : \A y \in xs : x >= y
After(xs, cursor) == {x \in xs : x > cursor}
Prefix(xs) == {x \in xs : Cardinality({y \in xs : y <= x}) <= Budget}
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "Import", imported |-> {}, importCursor |-> 0,
  selected |-> <<0,0,0>>, durableE |-> {}, acknowledged |-> FALSE,
  cache |-> E, cacheRef |-> <<0,0,0>>, bound |-> FALSE, pin |-> TRUE,
  frontier |-> 0, delta |-> {}, roots |-> {}, replaced |-> FALSE,
  lost |-> FALSE, crashed |-> FALSE, recovered |-> FALSE,
  captureRef |-> <<0,0,0>>, captureE |-> {}, captureD |-> {}, captureF |-> 0,
  keepE |-> {}, keepD |-> {}, gatherCursor |-> 0, cursor |-> 0,
  visited |-> {}, added |-> {}, pending |-> 0, consumed |-> {},
  durableUnion |-> {}, sealed |-> FALSE, proof |-> {}, retired |-> {},
  usedCache |-> FALSE, usedFallback |-> FALSE, usedAfterChurn |-> FALSE,
  rejected |-> FALSE, lastWork |-> 0, unionPublished |-> FALSE,
  partialAtCrash |-> FALSE, ackLost |-> FALSE]

Open == s.phase \in {"Import", "Publish", "AwaitAck", "Ready"}
Import == /\ s.phase = "Import" /\ After(E,s.importCursor) # {}
  /\ LET batch == Prefix(After(E,s.importCursor)) IN
     s' = [s EXCEPT !.imported = @ \cup batch, !.importCursor = Max(batch),
        !.lastWork = Cardinality(batch)]
FinishImport == /\ s.phase = "Import"
  /\ (s.imported = E \/ Fault = "PartialImport")
  /\ s' = [s EXCEPT !.phase = "Publish",
       !.bound = Fault = "EarlyBind", !.cacheRef = Ref]
Publish == /\ s.phase = "Publish"
  /\ s' = [s EXCEPT !.phase = "AwaitAck", !.selected = Ref,
       !.durableE = s.imported]
Ack == /\ s.phase = "AwaitAck"
  /\ s' = [s EXCEPT !.phase = "Ready", !.acknowledged = TRUE,
       !.bound = Source = "Worker", !.cacheRef = s.selected]
(* A commit can occur during import/preparation or after completion. Neither
   invalidates E. Host roots may additionally expose identity 5 without a
   publication; the existing F root gate must reject it. *)
Commit == /\ (Open \/ (Fault = "LateCommit" /\ s.phase = "AddDelta"))
  /\ s.frontier = 0
  /\ \E d \in {{2,3}, {4}, {}} :
       s' = [s EXCEPT !.frontier = 1, !.delta = d, !.roots = d]
ExposeRoot == /\ Open /\ 5 \notin s.roots
  /\ s' = [s EXCEPT !.roots = @ \cup {5}]
(* Recapture may select a different same-epoch, same-count completed set. A
   stale cache remains present so validation, rather than construction, is
   tested. Implementations may eagerly discard it instead. *)
Replace == /\ s.phase = "Ready" /\ ~s.replaced
  /\ \E r \in {OtherRef, OtherStore} :
     s' = [s EXCEPT !.selected = r, !.durableE = {1,4}, !.replaced = TRUE,
        !.cacheRef = IF Fault = "Rebind" THEN r ELSE @]
Lose == /\ s.phase = "Ready" /\ ~s.lost
  /\ s' = [s EXCEPT !.cache = {}, !.bound = FALSE, !.lost = TRUE]
EarlyUnpin == /\ Fault = "EarlyUnpin" /\ Open /\ s.pin
  /\ s' = [s EXCEPT !.pin = FALSE]

CacheValid == s.bound /\ (s.cacheRef = s.selected \/ Fault = "IgnoreRef")
Capture == /\ s.phase = "Ready"
  /\ LET fast == CacheValid \/ (Fault = "UseLost" /\ s.lost)
         d == IF Fault = "OmitDelta" THEN {} ELSE s.delta
     IN s' = [s EXCEPT !.phase = IF fast THEN "Reconcile" ELSE "Gather",
       !.captureRef = s.selected, !.captureE = s.durableE,
       !.captureD = s.delta, !.captureF = s.frontier,
       !.keepE = IF fast THEN s.cache ELSE {}, !.keepD = d,
       !.unionPublished = FALSE,
       !.usedCache = fast, !.usedFallback = ~fast,
       !.usedAfterChurn = fast /\ s.frontier > 0,
       !.lastWork = IF Fault = "EagerUnion" THEN Cardinality(s.durableE \cup d) ELSE 0]
Gather == /\ s.phase = "Gather" /\ After(s.captureE,s.gatherCursor) # {}
  /\ LET batch == Prefix(After(s.captureE,s.gatherCursor)) IN
     s' = [s EXCEPT !.keepE = @ \cup batch, !.gatherCursor = Max(batch),
       !.lastWork = Cardinality(batch)]
GatherDone == /\ s.phase = "Gather" /\ s.keepE = s.captureE
  /\ s' = [s EXCEPT !.phase = "Reconcile"]

(* No union is built by the algorithm: each successor does two ordered seeks
   and returns the smaller value; equal successors are emitted once. The
   mathematical union below appears only in the independent oracle. *)
NextId == LET a == After(s.keepE,s.cursor)
              b == After(s.keepD,s.cursor)
          IN IF a = {} THEN Min(b)
             ELSE IF b = {} THEN Min(a)
             ELSE IF Fault = "MaxSuccessor" THEN Max({Min(a),Min(b)})
             ELSE Min({Min(a),Min(b)})
Reconcile == /\ s.phase = "Reconcile"
  /\ (After(s.keepE,s.cursor) # {} \/ After(s.keepD,s.cursor) # {})
  /\ LET id == NextId IN
     s' = [s EXCEPT !.visited = @ \cup {id}, !.cursor = id, !.lastWork = 1,
       !.keepD = IF Fault = "ConsumeDelta" THEN @ \ {id} ELSE @]
ReconcileDone == /\ s.phase = "Reconcile"
  /\ After(s.keepE,s.cursor) = {} /\ After(s.keepD,s.cursor) = {}
  /\ s' = [s EXCEPT !.phase = "Roots"]
RootOK == \A r \in s.roots : r \in s.keepE \/ r \in s.keepD
ValidateRoots == /\ s.phase = "Roots" /\ (RootOK \/ Fault = "IgnoreRoots")
  /\ s' = [s EXCEPT !.phase = "AddDelta"]
RejectRoots == /\ s.phase = "Roots" /\ ~RootOK /\ Fault # "IgnoreRoots"
  /\ s' = [s EXCEPT !.phase = "Rejected", !.rejected = TRUE]
(* D remains a set through reconciliation/root validation. During AddDelta a
   pending ID is retained until retain_completed accepts it; flush/yield may
   occur with that pending ID. consumed is an abstract ordered cursor. *)
TakeDelta == /\ s.phase = "AddDelta" /\ s.pending = 0
  /\ s.keepD \ s.consumed # {}
  /\ LET id == Min(s.keepD \ s.consumed) IN
     s' = [s EXCEPT !.pending = id, !.consumed = @ \cup {id}]
AcceptDelta == /\ s.phase = "AddDelta" /\ s.pending # 0
  /\ s' = [s EXCEPT !.added = @ \cup {s.pending}, !.pending = 0, !.lastWork = 1]
DropPending == /\ Fault = "DropPending" /\ s.pending # 0
  /\ s' = [s EXCEPT !.pending = 0]
(* An acknowledged intermediate Keep manifest can contain a strict prefix of
   D. It is durable completed-mark evidence, but carries NO final F context.
   The original summary is no longer consulted once closing owns its sets. *)
FlushKeep == /\ s.phase = "AddDelta" /\ s.added # {} /\ ~s.unionPublished
  /\ s' = [s EXCEPT !.selected = UnionRef,
       !.durableE = s.captureE \cup s.added, !.unionPublished = TRUE]
Drain == /\ s.phase = "AddDelta"
  /\ (s.keepD \ s.consumed = {} \/ Fault = "EarlyDrain")
  /\ s.pending = 0
  /\ s' = [s EXCEPT !.phase = "Seal", !.durableUnion = s.captureE \cup s.added]
Seal == /\ s.phase = "Seal"
  /\ s' = [s EXCEPT !.phase = "Sealed", !.sealed = TRUE,
       !.proof = Ids \ s.durableUnion, !.pin = FALSE]
Retire == /\ s.phase = "Sealed"
  /\ s' = [s EXCEPT !.retired = s.proof]
EarlyRetire == /\ Fault = "EarlyRetire" /\ s.phase = "Seal"
  /\ s' = [s EXCEPT !.retired = Ids \ s.durableUnion]

(* Durable publication can win while acknowledgement is lost. All volatile
   caches/cursors disappear; recovery selects only durable authority. *)
Crash == /\ ~s.crashed /\ s.phase # "Rejected"
  /\ s' = [s EXCEPT !.phase = "Recover", !.crashed = TRUE,
       !.cache = {}, !.bound = FALSE, !.pin = FALSE,
       !.keepE = {}, !.keepD = {}, !.pending = 0,
       !.ackLost = s.phase = "AwaitAck",
       !.partialAtCrash = s.unionPublished /\ s.added # s.captureD]
Recover == /\ s.phase = "Recover"
  /\ s' = [s EXCEPT !.phase = IF s.sealed THEN "Sealed"
                     ELSE IF s.selected = <<0,0,0>> THEN "Import" ELSE "Ready",
       !.recovered = TRUE, !.pin = ~s.sealed,
       !.cache = IF s.selected = <<0,0,0>> THEN E ELSE {}, !.bound = FALSE,
       !.acknowledged = s.selected # <<0,0,0>>,
       !.imported = {}, !.importCursor = 0, !.gatherCursor = 0, !.cursor = 0,
       !.visited = {}, !.added = {}, !.consumed = {},
       !.usedCache = FALSE, !.usedFallback = FALSE]

Next == Import \/ FinishImport \/ Publish \/ Ack \/ Commit \/ ExposeRoot
  \/ Replace \/ Lose \/ EarlyUnpin \/ Capture \/ Gather \/ GatherDone
  \/ Reconcile \/ ReconcileDone \/ ValidateRoots \/ RejectRoots
  \/ TakeDelta \/ AcceptDelta \/ DropPending \/ FlushKeep \/ Drain \/ Seal \/ Retire
  \/ EarlyRetire \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.imported \subseteq Ids /\ s.keepE \subseteq Ids
  /\ s.keepD \subseteq Ids /\ s.visited \subseteq Ids /\ s.retired \subseteq Ids
  /\ s.pending \in 0..5 /\ s.cursor \in 0..5
WorkerProtected == s.phase \notin {"Recover", "Sealed", "Rejected"} => s.pin
CacheCommitted == s.bound => s.acknowledged
CompleteExact == s.selected = Ref => s.durableE = E
Closing == s.phase \in {"Reconcile","Roots","AddDelta","Seal"}
ExactHandoff == Closing => s.keepE = s.captureE
DeltaIntact == Closing => s.keepD = s.captureD
PrefixExact == s.phase \in {"Reconcile","Roots","AddDelta","Seal"} =>
  s.visited = {id \in s.captureE \cup s.captureD : id <= s.cursor}
ReconciledAll == s.phase \in {"Roots","AddDelta","Seal"} =>
  s.visited = s.captureE \cup s.captureD
RootValidated == s.phase \in {"AddDelta","Seal"} =>
  s.roots \subseteq s.captureE \cup s.captureD
ExclusiveF == s.phase \in {"Gather","Reconcile","Roots","AddDelta","Seal"} =>
  s.frontier = s.captureF /\
    (s.selected = s.captureRef \/ (s.unionPublished /\ s.selected = UnionRef))
DeltaPersisted == s.phase = "Seal" => s.durableUnion = s.captureE \cup s.captureD
SealSound == s.sealed =>
  s.proof \cap (s.durableE \cup s.delta \cup s.roots) = {}
RetirementAuthorized == s.retired # {} => s.sealed /\ s.retired \subseteq s.proof
BoundedWork == s.lastWork <= Budget
NoFastChurn == ~s.usedAfterChurn
NoFallback == ~s.usedFallback
NoRecoveryFallback == ~(s.recovered /\ s.usedFallback)
NoStaleFallback == ~(s.replaced /\ s.usedFallback)
NoLossFallback == ~(s.lost /\ s.usedFallback)
NoRootRejection == ~s.rejected
NoFastSeal == ~(s.sealed /\ s.usedCache)
NoRecoveredRetire == ~(s.recovered /\ s.retired # {})
NoOverlapSeal == ~(s.sealed /\ s.usedCache /\ s.captureD = {2,3})
NoFallbackSeal == ~(s.sealed /\ s.usedFallback)
NoLostAckSeal == ~(s.sealed /\ s.usedFallback /\ s.ackLost)
NoPartialRecoverySeal == ~(s.sealed /\ s.usedFallback /\ s.partialAtCrash)
=============================================================================
