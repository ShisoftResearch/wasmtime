--------------------------- MODULE DerivedSpill ---------------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANT Fault
ASSUME Fault \in {"none", "BaseReadBeforeOverlay", "ScratchLossMeansEmpty",
  "LookupErrorMeansDead", "PrepareMakesVisible", "UnpublishedSpillGrantsAuthority",
  "PartialTraversalGrantsCoverage", "CommitBeforeOverlayReserve",
  "IgnoreOldNewOverlap", "RestoreOldBaseOnFailure", "RetryUnknownCommitAsNew"}
Keys == {1,17}
Snapshot(t) == [k \in Keys |-> IF k = 1 THEN (IF t = 0 THEN 1 ELSE 2)
                              ELSE IF t < 2 THEN 1 ELSE 0]
Key(n) == IF n = 1 THEN 1 ELSE 17
Value(n) == IF n = 1 THEN 2 ELSE 0
VARIABLES tx, request, history, phase, overlayKey, overlayValue, index,
  installed, stage, cursor, image, ready, reserved, cleanup, crashed, lost,
  aborted, oldFreed, outcome, answer, readAt, queried, validRead, oldRead
vars == <<tx,request,history,phase,overlayKey,overlayValue,index,installed,
  stage,cursor,image,ready,reserved,cleanup,crashed,lost,aborted,oldFreed,
  outcome,answer,readAt,queried,validRead,oldRead>>
Init == /\ tx = 0 /\ request = 1 /\ history = <<>> /\ phase = "idle"
  /\ overlayKey = 0 /\ overlayValue = 0 /\ index = Snapshot(0)
  /\ installed = 0 /\ stage = 0 /\ cursor = 0 /\ image = Snapshot(0)
  /\ ready = TRUE /\ reserved = FALSE /\ cleanup = 0 /\ crashed = FALSE
  /\ lost = FALSE /\ aborted = FALSE /\ oldFreed = FALSE
  /\ outcome = "none" /\ answer = 0 /\ readAt = 0 /\ queried = 1
  /\ validRead = TRUE /\ oldRead = FALSE
Effective == [k \in Keys |->
  IF Fault = "PrepareMakesVisible" /\ phase = "prepared" /\ k = Key(request)
    THEN Value(request)
  ELSE IF k = overlayKey THEN overlayValue ELSE index[k]]

Prepare ==
  /\ phase = "idle" /\ ready /\ request <= 2
  /\ overlayKey = 0 \/ (Fault = "RetryUnknownCommitAsNew" /\ overlayKey = Key(request))
       \/ Fault = "CommitBeforeOverlayReserve"
  /\ phase' = "prepared"
  /\ reserved' = (overlayKey = 0 \/ (Fault = "RetryUnknownCommitAsNew" /\ overlayKey = Key(request)))
  /\ UNCHANGED <<tx,request,history,overlayKey,overlayValue,index,installed,
    stage,cursor,image,ready,cleanup,crashed,lost,aborted,oldFreed,
    outcome,answer,readAt,queried,validRead,oldRead>>
CommitLP ==
  /\ phase = "prepared" /\ (reserved \/ Fault = "CommitBeforeOverlayReserve")
  /\ tx' = request /\ history' = Append(history,request)
  /\ overlayKey' = Key(request) /\ overlayValue' = Value(request)
  /\ phase' = "unknown"
  /\ UNCHANGED <<request,index,installed,stage,cursor,image,ready,reserved,
    cleanup,crashed,lost,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
Resolve ==
  /\ phase = "unknown" /\ phase' = "idle" /\ reserved' = FALSE
  /\ request' = IF Fault = "RetryUnknownCommitAsNew" THEN request ELSE tx+1
  /\ UNCHANGED <<tx,history,overlayKey,overlayValue,index,installed,stage,cursor,
    image,ready,cleanup,crashed,lost,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
BeginSpill ==
  /\ phase = "idle" /\ ready /\ overlayKey # 0
  /\ cleanup = 0 \/ Fault = "IgnoreOldNewOverlap"
  /\ phase' = "spill" /\ stage' = tx /\ cursor' = 0 /\ image' = Snapshot(0)
  /\ overlayKey' = IF Fault = "UnpublishedSpillGrantsAuthority" THEN 0 ELSE overlayKey
  /\ installed' = IF Fault = "UnpublishedSpillGrantsAuthority" THEN tx ELSE installed
  /\ UNCHANGED <<tx,request,history,overlayValue,index,ready,reserved,cleanup,
    crashed,lost,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
BuildStep ==
  /\ phase \in {"spill","recovery"} /\ cursor < 2
  /\ image' = [image EXCEPT ![Key(cursor+1)] = Snapshot(tx)[Key(cursor+1)]]
  /\ cursor' = cursor+1
  /\ UNCHANGED <<tx,request,history,phase,overlayKey,overlayValue,index,installed,
    stage,ready,reserved,cleanup,crashed,lost,aborted,oldFreed,
    outcome,answer,readAt,queried,validRead,oldRead>>
Install ==
  /\ phase \in {"spill","recovery"}
  /\ cursor = 2 \/ Fault = "PartialTraversalGrantsCoverage"
  /\ index' = image /\ installed' = tx /\ ready' = TRUE
  /\ overlayKey' = 0 /\ phase' = "idle" /\ cleanup' = 1
  /\ request' = tx+1
  /\ UNCHANGED <<tx,history,overlayValue,stage,cursor,image,reserved,crashed,
    lost,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
AbortBuild ==
  /\ phase = "spill" /\ ~aborted /\ aborted' = TRUE /\ phase' = "idle"
  /\ index' = IF Fault = "RestoreOldBaseOnFailure" THEN Snapshot(0) ELSE index
  /\ overlayKey' = IF Fault = "RestoreOldBaseOnFailure" THEN 0 ELSE overlayKey
  /\ UNCHANGED <<tx,request,history,overlayValue,installed,stage,cursor,image,
    ready,reserved,cleanup,crashed,lost,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
Cleanup ==
  /\ cleanup = 1 /\ cleanup' = 0
  /\ UNCHANGED <<tx,request,history,phase,overlayKey,overlayValue,index,installed,
    stage,cursor,image,ready,reserved,crashed,lost,aborted,oldFreed,
    outcome,answer,readAt,queried,validRead,oldRead>>
Crash ==
  /\ ~crashed /\ crashed' = TRUE /\ phase' = "recovery" /\ ready' = FALSE
  /\ index' = Snapshot(0) /\ image' = Snapshot(0) /\ installed' = 0
  /\ overlayKey' = 0 /\ cursor' = 0 /\ cleanup' = 0 /\ reserved' = FALSE
  /\ request' = tx+1
  /\ UNCHANGED <<tx,history,overlayValue,stage,lost,aborted,oldFreed,
    outcome,answer,readAt,queried,validRead,oldRead>>
ScratchLoss ==
  /\ ready /\ phase = "idle" /\ ~lost /\ lost' = TRUE
  /\ ready' = FALSE /\ phase' = "broken" /\ index' = Snapshot(0) /\ overlayKey' = 0
  /\ UNCHANGED <<tx,request,history,overlayValue,installed,stage,cursor,image,
    reserved,cleanup,crashed,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
Rebuild ==
  /\ phase = "broken" /\ phase' = "recovery" /\ cursor' = 0
  /\ image' = Snapshot(0) /\ cleanup' = 0 /\ reserved' = FALSE
  /\ UNCHANGED <<tx,request,history,overlayKey,overlayValue,index,installed,
    stage,ready,crashed,lost,aborted,oldFreed,outcome,answer,readAt,queried,validRead,oldRead>>
RetireSupersededBase ==
  /\ tx >= 1 /\ ~oldFreed /\ oldFreed' = TRUE
  /\ UNCHANGED <<tx,request,history,phase,overlayKey,overlayValue,index,installed,
    stage,cursor,image,ready,reserved,cleanup,crashed,lost,aborted,
    outcome,answer,readAt,queried,validRead,oldRead>>
Query ==
  /\ \E k \in Keys :
    /\ queried' = k /\ readAt' = tx /\ validRead' = ready
    /\ outcome' = IF ready \/ Fault \in {"ScratchLossMeansEmpty","LookupErrorMeansDead"}
                   THEN "value" ELSE "error"
    /\ answer' = IF ready THEN Effective[k] ELSE IF Fault = "LookupErrorMeansDead" THEN 0 ELSE Snapshot(0)[k]
    /\ oldRead' = (Fault = "BaseReadBeforeOverlay" /\ k = 1 /\ oldFreed)
  /\ UNCHANGED <<tx,request,history,phase,overlayKey,overlayValue,index,installed,
    stage,cursor,image,ready,reserved,cleanup,crashed,lost,aborted,oldFreed>>
Next == Prepare \/ CommitLP \/ Resolve \/ BeginSpill \/ BuildStep \/ Install
  \/ AbortBuild \/ Cleanup \/ Crash \/ ScratchLoss \/ Rebuild
  \/ RetireSupersededBase \/ Query
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Prepare) /\ WF_vars(CommitLP) /\ WF_vars(Resolve)
  /\ WF_vars(BeginSpill) /\ WF_vars(BuildStep) /\ WF_vars(Install)
  /\ WF_vars(Cleanup) /\ WF_vars(Rebuild)
TypeOK == /\ tx \in 0..2 /\ request \in 1..3 /\ history \in Seq(1..2)
  /\ Len(history) <= 2 /\ phase \in {"idle","prepared","unknown","spill","recovery","broken"}
  /\ overlayKey \in {0,1,17} /\ overlayValue \in 0..2
  /\ index \in [Keys -> 0..2] /\ image \in [Keys -> 0..2]
  /\ installed \in 0..2 /\ stage \in 0..2 /\ cursor \in 0..2
  /\ ready \in BOOLEAN /\ reserved \in BOOLEAN /\ cleanup \in 0..1
  /\ crashed \in BOOLEAN /\ lost \in BOOLEAN /\ aborted \in BOOLEAN /\ oldFreed \in BOOLEAN
  /\ outcome \in {"none","value","error"} /\ answer \in 0..2 /\ readAt \in 0..2
  /\ queried \in Keys /\ validRead \in BOOLEAN /\ oldRead \in BOOLEAN
CommittedWinnerExact == ready => Effective = Snapshot(tx)
LookupFailClosed == outcome = "value" => validRead
LookupExact == outcome = "value" /\ validRead => answer = Snapshot(readAt)[queried]
NoSupersededBaseRead == ~oldRead
LPHasReservation == phase = "unknown" => reserved
AggregateRootBound == 1 + cleanup + (IF phase = "spill" THEN 1 ELSE 0) <= 2
ExactlyOnceLP == Len(history) = Cardinality({history[i] : i \in 1..Len(history)})
EventuallyRebuilt == <>(tx = 2 /\ ready /\ installed = 2 /\ overlayKey = 0 /\ cleanup = 0)
NoCommittedSpillWitness == ~(installed = 2 /\ ready /\ index = Snapshot(2))
NoLostAckRecoveryWitness == ~(crashed /\ tx > 0 /\ ready /\ installed = tx)
=============================================================================
