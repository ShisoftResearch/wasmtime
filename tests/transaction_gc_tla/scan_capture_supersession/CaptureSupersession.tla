------------------------- MODULE CaptureSupersession -------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Scenario, Fault, Cycles
ASSUME Cycles \in {1,2}
VARIABLE s
vars == <<s>>
Roles == {"log","object","undo"}
Objects == {1,2,3}
\* Durable root 1 reaches 2; host/bridge root 3 is independently live.
Edges == {<<1,2>>}
Required == {1,3} \cup {e[2] : e \in Edges}
GoodCopies == IF Scenario = "graph" THEN {1,2} ELSE Objects
GoodClasses == {"roots","tableClear","size","layout","linear","copies"}
Classes == IF Scenario = "class" THEN GoodClasses \ {"tableClear"} ELSE GoodClasses
Bad(f) == Fault = f
Init == s = [phase |-> "resolve", cycle |-> 1, old |-> TRUE,
 headers |-> Roles, sealed |-> FALSE, sealValid |-> FALSE, installed |-> FALSE,
 lp |-> "unknown", outcome |-> IF Scenario = "ackAbort" THEN "abort" ELSE "commit",
 actual |-> IF Scenario = "ackAbort" THEN 10 ELSE 20,
 target |-> 0, durable |-> 0, copies |-> {}, classes |-> {},
 raw |-> TRUE, intent |-> "uncertain", foreign |-> Scenario = "owner",
 lease |-> Scenario = "lease", endpoint |-> <<7,2,3>>, observed |-> <<7,2,3>>,
 successor |-> 4, objFloor |-> 6, undoFloor |-> 9, epochFloor |-> 2,
 oldRoots |-> TRUE, pgcPages |-> TRUE, rawRead |-> FALSE,
 crash |-> FALSE, beforeSeen |-> FALSE, afterSeen |-> FALSE,
 resolvedSeen |-> FALSE, resetSeen |-> FALSE, reclaimed |-> 0,
 reused |-> FALSE, staleUndo |-> FALSE, fakeCommit |-> FALSE,
 partialCrash |-> FALSE, foreignWrite |-> FALSE,
 rejected |-> FALSE, done |-> FALSE]
Resolve == /\ s.phase = "resolve"
 /\ s' = [s EXCEPT !.lp = IF Scenario = "unknown" THEN "unknown" ELSE s.outcome,
     !.raw = Scenario = "raw", !.intent = IF Scenario = "intent" THEN "uncertain" ELSE "settled",
     !.resolvedSeen = Scenario \in {"normal","ackAbort"}, !.phase = "prepare"]
Prepare == /\ s.phase = "prepare"
 /\ s' = [s EXCEPT !.target = IF s.lp = "abort" THEN 10 ELSE 20,
      !.copies = GoodCopies, !.classes = Classes,
      !.observed = IF Scenario = "end" THEN <<7,2,2>> ELSE s.endpoint,
      !.successor = IF Scenario = "successor" THEN 3 ELSE 4,
      !.objFloor = IF Scenario = "objectFloor" THEN 5 ELSE 6,
      !.undoFloor = IF Scenario = "undoFloor" THEN 8 ELSE 9,
      !.epochFloor = IF Scenario = "epoch" THEN s.cycle ELSE s.cycle+1,
      !.phase = "fence"]
Fence == /\ s.phase = "fence"
 /\ s' = [s EXCEPT !.durable = IF Scenario = "unfenced" THEN 0 ELSE s.target,
      !.phase = "seal"]
GraphOK == Required \subseteq s.copies /\ s.classes = GoodClasses
EndOK == s.observed = s.endpoint /\ s.successor = 4 /\ ~s.lease
FloorsOK == s.objFloor >= 6 /\ s.undoFloor >= 9 /\ s.epochFloor > s.cycle
Resolved == s.lp = s.outcome /\ ~s.raw /\ s.intent = "settled"
LinearOK == s.durable = s.actual
ProducerOK == GraphOK /\ EndOK /\ FloorsOK /\ Resolved /\ LinearOK /\ ~s.foreign
\* These are individual producer obligations, not a trusted caller proof flag.
Accept == /\ (GraphOK \/ Bad("skipGraph"))
 /\ (EndOK \/ Bad("skipEnd")) /\ (FloorsOK \/ Bad("skipFloors"))
 /\ ((s.lp = s.outcome) \/ Bad("guessAck"))
 /\ (~s.raw \/ Bad("skipRaw")) /\ (s.intent = "settled" \/ Bad("skipIntent"))
 /\ (LinearOK \/ Bad("skipFence")) /\ (~s.foreign \/ Bad("skipOwner"))
Seal == /\ s.phase = "seal"
 /\ s' = [s EXCEPT !.sealed = Accept, !.sealValid = Accept /\ ProducerOK,
      !.fakeCommit = Accept /\ Bad("fakeCommit"),
      !.rejected = ~Accept, !.done = ~Accept,
      !.phase = IF Accept THEN "install" ELSE "done"]
Install == /\ s.phase = "install"
 /\ s' = [s EXCEPT !.installed = TRUE, !.resetSeen = TRUE,
      !.oldRoots = FALSE, !.pgcPages = FALSE, !.phase = "retire"]
Retire == /\ s.phase = "retire" /\ s.headers # {}
 /\ \E role \in s.headers:
    s' = [s EXCEPT !.headers = @ \ {role}, !.old = FALSE,
         !.reclaimed = @ + 1]
Finish == /\ s.phase = "retire" /\ s.headers = {}
 /\ s' = [s EXCEPT !.phase = IF s.cycle < Cycles THEN "next" ELSE "done",
      !.done = s.cycle = Cycles]
NextCycle == /\ s.phase = "next"
 /\ s' = [s EXCEPT !.cycle = @+1, !.old = TRUE, !.headers = Roles,
     !.sealed = FALSE, !.sealValid = FALSE, !.installed = FALSE,
     !.lp = "unknown", !.raw = TRUE, !.intent = "uncertain",
     !.oldRoots = TRUE, !.pgcPages = TRUE, !.reused = TRUE,
     !.phase = "resolve"]
\* One crash anywhere in either finite cycle; immutable selected receipt survives.
Crash == /\ ~s.crash /\ ~s.done /\ s.phase # "next"
 /\ s' = [s EXCEPT !.crash = TRUE,
     !.beforeSeen = ~s.sealed, !.afterSeen = s.sealed,
     !.partialCrash = s.sealed /\ s.headers # {} /\ s.headers # Roles,
     !.phase = "recover"]
Recover == /\ s.phase = "recover"
 /\ IF s.sealed THEN
      s' = [s EXCEPT !.installed = TRUE, !.resetSeen = TRUE,
          !.oldRoots = FALSE, !.pgcPages = FALSE,
          !.staleUndo = Bad("replayOldUndo"), !.phase = "retire"]
    ELSE s' = [s EXCEPT !.rawRead = ~s.old \/ ~s.pgcPages \/ ~s.oldRoots,
          !.phase = "resolve"]
EarlyRetire == /\ Bad("earlyRetire") /\ ~s.sealed /\ ~s.done
 /\ s' = [s EXCEPT !.old = FALSE, !.pgcPages = FALSE]
StaleWriter == /\ Bad("allowStaleWriter") /\ s.sealed /\ ~s.done
 /\ s' = [s EXCEPT !.foreignWrite = TRUE]
Next == Resolve \/ Prepare \/ Fence \/ Seal \/ Install \/ Retire \/ Finish
        \/ NextCycle \/ Crash \/ Recover \/ EarlyRetire \/ StaleWriter
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
TypeOK == /\ s.cycle \in 1..Cycles /\ s.headers \subseteq Roles
 /\ s.lp \in {"unknown","commit","abort"} /\ s.copies \subseteq Objects
 /\ s.reclaimed \in 0..(3*Cycles)
SealHasCompleteReplacement == s.sealed => s.sealValid
OldAuthorityBeforeSeal == ~s.sealed /\ ~s.done => s.old /\ s.pgcPages /\ s.oldRoots
ResetOnlyAfterSeal == s.installed => s.sealed /\ s.sealValid
NoFakeCommit == ~s.fakeCommit
NoStaleUndo == ~s.staleUndo
NoFutureWriter == ~s.foreignWrite
NoLostRestart == ~s.rawRead
EventuallyDone == <>s.done
NeverBeforeCrash == ~s.beforeSeen
NeverAfterCrash == ~s.afterSeen
NeverResolvedAck == ~s.resolvedSeen
NeverReset == ~s.resetSeen
NeverReuse == ~s.reused
NeverFullReclaim == s.reclaimed < 3*Cycles
NeverRejected == ~s.rejected
NeverPartialRetirementCrash == ~s.partialCrash
=============================================================================
