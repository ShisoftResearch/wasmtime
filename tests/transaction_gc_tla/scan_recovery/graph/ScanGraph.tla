------------------------------ MODULE ScanGraph ------------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Scenario, Fault
ASSUME /\ Scenario \in {"live","dead","edge","missing"}
  /\ Fault \in {"none","AcceptRawOrphan","IgnoreRootUpdate","HighestRemainingIsLive",
    "OldReadableMeansLive","MissingBodyAsAbsence","FallbackOlderReadable",
    "AdmitBeforeComplete","ReadDeadBeforeTrace","DirectRootsOnly"}
Keys == {1,17}
\* Eligible committed metadata: object1 v1, object17 v1 and a newer v2.
\* The old v1 body remains stored. Raw object17 v9 has no LP/certificate.
OldVersionStored == TRUE
RawOrphanStored == TRUE
FinalRoots == CASE Scenario = "dead" -> {} [] Scenario = "edge" -> {1} [] OTHER -> {17}
ExpectedLive == IF Scenario = "dead" THEN {} ELSE {1,17}
LatestVersion(k) == IF k = 1 THEN 1 ELSE 2
ChosenVersion(k) == IF k = 1 THEN 1
  ELSE IF Fault = "AcceptRawOrphan" THEN 9
  ELSE IF Fault = "FallbackOlderReadable" /\ Scenario = "missing" THEN 1 ELSE 2
BodyAvailable(k,v) == k = 1 \/ v \in {1,9} \/ Scenario \notin {"dead","missing"}
Edges(k,v) == IF Scenario = "edge" /\ k = 1 THEN {17}
  ELSE IF k = 17 /\ v = 2 /\ Scenario \in {"live","missing"} THEN {1} ELSE {}
VARIABLE s
vars == <<s>>
Init == s = [phase |-> 0, metadataDone |-> FALSE, rootsDone |-> FALSE,
  roots |-> {}, candidates |-> {}, versions |-> [k \in Keys |-> 0],
  todo |-> {}, visited |-> {}, reads |-> {}, error |-> FALSE,
  table |-> {}, admitted |-> FALSE, done |-> FALSE, crashed |-> FALSE]
ScanCommittedMetadata ==
  /\ s.phase = 0
  /\ s' = [s EXCEPT !.phase = 1, !.metadataDone = TRUE, !.candidates = Keys,
       !.versions = [k \in Keys |-> ChosenVersion(k)]]
ScanRootUpdates ==
  /\ s.phase = 1
  /\ LET roots == IF Fault = "IgnoreRootUpdate" THEN {1} ELSE FinalRoots
     IN s' = [s EXCEPT !.phase = 2, !.rootsDone = TRUE, !.roots = roots, !.todo = roots,
       !.candidates = IF Fault = "DirectRootsOnly" THEN @ \cap roots ELSE @]
BeginTrace ==
  /\ s.phase = 2
  /\ s' = [s EXCEPT !.phase = 3,
       !.reads = IF Fault = "ReadDeadBeforeTrace" THEN s.candidates ELSE @,
       !.error = IF Fault = "ReadDeadBeforeTrace"
          THEN \E k \in s.candidates : ~BodyAvailable(k,s.versions[k]) ELSE @]
TraceOne ==
  /\ s.phase = 3 /\ s.todo \ s.visited # {}
  /\ \E k \in s.todo \ s.visited :
    /\ \A j \in s.todo \ s.visited : k <= j
    /\ LET available == k \in s.candidates /\ BodyAvailable(k,s.versions[k])
           ignoreMissing == Fault = "MissingBodyAsAbsence"
       IN s' = [s EXCEPT !.reads = @ \cup {k}, !.todo = @ \ {k},
          !.visited = IF available THEN @ \cup {k} ELSE @,
          !.todo = IF available THEN (s.todo \ {k}) \cup (Edges(k,s.versions[k]) \ s.visited) ELSE s.todo \ {k},
          !.error = (@ \/ (~available /\ ~ignoreMissing))]
TraceComplete ==
  /\ s.phase = 3 /\ s.todo \ s.visited = {}
  /\ s' = [s EXCEPT !.phase = 4]
Install ==
  /\ s.phase = 4 \/ (Fault = "AdmitBeforeComplete" /\ s.phase < 4)
  /\ s' = [s EXCEPT !.phase = 5, !.done = TRUE, !.admitted = ~s.error,
       !.table = IF s.error THEN {}
         ELSE IF Fault \in {"HighestRemainingIsLive","OldReadableMeansLive"}
              THEN s.candidates ELSE s.visited]
Crash ==
  /\ ~s.crashed
  /\ s' = [s EXCEPT !.crashed = TRUE, !.phase = 0, !.metadataDone = FALSE,
    !.rootsDone = FALSE, !.roots = {}, !.candidates = {}, !.todo = {}, !.visited = {},
    !.reads = {}, !.error = FALSE, !.table = {}, !.admitted = FALSE, !.done = FALSE,
    !.versions = [k \in Keys |-> 0]]
Next == ScanCommittedMetadata \/ ScanRootUpdates \/ BeginTrace \/ TraceOne \/ TraceComplete \/ Install \/ Crash
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(ScanCommittedMetadata) /\ WF_vars(ScanRootUpdates)
  /\ WF_vars(BeginTrace) /\ WF_vars(TraceOne) /\ WF_vars(TraceComplete) /\ WF_vars(Install)
TypeOK == /\ s.phase \in 0..5 /\ s.metadataDone \in BOOLEAN /\ s.rootsDone \in BOOLEAN
  /\ s.roots \subseteq Keys /\ s.candidates \subseteq Keys /\ s.todo \subseteq Keys
  /\ s.visited \subseteq Keys /\ s.reads \subseteq Keys /\ s.table \subseteq Keys
  /\ s.versions \in [Keys -> {0,1,2,9}] /\ s.error \in BOOLEAN /\ s.admitted \in BOOLEAN
  /\ s.done \in BOOLEAN /\ s.crashed \in BOOLEAN
LatestCommittedSelection == s.metadataDone => \A k \in Keys : s.versions[k] = LatestVersion(k)
CommittedRootsExact == s.rootsDone => s.roots = FinalRoots
AdmissionAfterComplete == s.admitted => s.metadataDone /\ s.rootsDone /\ s.todo \ s.visited = {} /\ ~s.error /\ s.done
NoDeadPayloadReads == Scenario = "dead" => s.reads = {}
FinalTableExact == s.admitted => s.table = ExpectedLive
MissingReachableBodyErrors == s.done /\ Scenario = "missing" => s.error /\ ~s.admitted /\ s.table = {}
ValidRecoverySucceeds == s.done /\ Scenario # "missing" => s.admitted /\ ~s.error
ErrorDoesNotAdmit == s.error /\ s.done => ~s.admitted
EventuallyComplete == <>s.done
NoDeadFilterWitness == ~(Scenario = "dead" /\ s.done /\ s.admitted /\ s.table = {} /\ OldVersionStored)
NoMissingErrorWitness == ~(Scenario = "missing" /\ s.done /\ s.error /\ ~s.admitted)
NoEdgeClosureWitness == ~(Scenario = "edge" /\ s.done /\ s.admitted /\ s.table = {1,17})
=============================================================================
