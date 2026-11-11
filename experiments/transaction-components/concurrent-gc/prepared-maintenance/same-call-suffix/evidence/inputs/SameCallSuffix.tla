----------------------- MODULE SameCallSuffix -----------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Mode, Scenario, Purpose, Scope, Fault, Goal
VARIABLE s
vars == <<s>>
A == <<0,7>>
B == <<1,7>>
C == <<0,8>>
D == <<1,9>>
P == <<0,10>>
Maintenance == <<0,99>>
All == {A,B,C,D,P,Maintenance}
Names == IF Scenario = "EmptyRegion" THEN {A,C,P} ELSE {A,B,C,D,P}
Order == IF Scenario = "EmptyRegion" THEN <<A,C,P>> ELSE <<A,B,C,D,P>>
NoPosition == [present |-> FALSE, region |-> 0, stream |-> 0, incarnation |-> 0,
               block |-> 0, generation |-> 0, sequence |-> 0,
               next_entry |-> 0, final_txid |-> 0]
Position(k, block, entry, tx) ==
    [present |-> TRUE, region |-> k[1], stream |-> k[2], incarnation |-> 17+k[1],
     block |-> block, generation |-> 4, sequence |-> 2,
     next_entry |-> entry, final_txid |-> tx]
FirstA == Position(A,11,2,10)
EndA == Position(A,12,1,11)
EndB == Position(B,22,3,11)
TailA == Position(A,12,4,12)
TailP == Position(P,32,2,14)
Truth(k) == IF k=A THEN EndA ELSE IF k=B THEN EndB ELSE NoPosition
CurrentTruth(k) == IF k=A /\ (s.nativeSuffix#0 \/ s.frontier#0)
                   THEN [EndA EXCEPT !.next_entry=5, !.final_txid=12]
                   ELSE Truth(k)
Events(k) == IF k=A THEN <<"Entry","CommitFirst","Entry","Commit","Pending">>
             ELSE IF k=B THEN <<"CommitGC">>
             ELSE IF k=P THEN <<"Pending">> ELSE <<>>
(* B represents a commit in an application namespace whose final entry has GC
   role: scan_cut observes every Commit, not just application-count increments.
   A's transaction starts in an earlier block than its closing LP. *)
HasProducer(k) == ~(Mode="Genesis" /\ k=D)
Base == IF Mode="Selected" THEN <<9,21>> ELSE <<0,0>>
Cohort == <<17,18>>
Anonymous == IF Mode="Selected" THEN 3 ELSE 0
Counts == [stream7 |-> 5, stream8 |-> 0, stream9 |-> 4]
ValidRecovery == Scenario \notin {"BadSuffix","BadHead","JoinError"}
ValidPhysical == Scenario # "BadPhysical"
SavedFound == Scenario # "AbsentSaved"
Fresh == /\ s.call=0 /\ s.frontier=0 /\ s.authority=Base
         /\ s.backing=0 /\ s.cohort=Cohort /\ s.permit
         /\ s.nativeSuffix=0
CanReuse == /\ Purpose="Capture" \/ Fault="ValidateReuse"
            /\ Scope="FOnly" \/ Fault="GenericReuse"
            /\ (s.call=0 \/ Fault="CrossCall")
            /\ (s.frontier=0 \/ Fault="IgnoreFrontier")
            /\ (s.authority=Base \/ Fault="IgnoreAuthority")
            /\ (s.backing=0 \/ Fault="IgnoreBacking")
            /\ (s.cohort=Cohort \/ Fault="IgnoreCohort")
            /\ (s.permit \/ Fault="IgnorePermit")
            /\ (s.nativeSuffix=0 \/ Fault="TrustCallback")
            /\ (s.recoverySucceeded \/ Fault \in {"PartialRecovery","IgnoreRecoveryError"})
            /\ (Scenario # "Synthetic" \/ Fault="SyntheticReuse")

Init == s=[phase |-> "Scan", keyAt |-> 1, eventAt |-> 1,
    last |-> NoPosition, obs |-> [k \in All |-> NoPosition], observed |-> {},
    finished |-> {}, recoverySucceeded |-> FALSE, errorSeen |-> FALSE,
    call |-> 0, frontier |-> 0, authority |-> Base, backing |-> 0,
    cohort |-> Cohort, permit |-> TRUE, nativeSuffix |-> 0, disturbed |-> FALSE,
    physicalChecked |-> FALSE, authorityChecked |-> FALSE,
    fast |-> FALSE, reused |-> {}, replayed |-> {}, replayWork |-> 0,
    result |-> [k \in All |-> NoPosition], resultNames |-> {},
    resultBase |-> Base, resultCohort |-> Cohort,
    resultAnonymous |-> Anonymous, resultCounts |-> Counts,
    resultReady |-> FALSE, badFreshness |-> FALSE, badRecovery |-> FALSE,
    badOrigin |-> FALSE, badScope |-> FALSE]

Read == /\ s.phase="Scan" /\ s.keyAt<=Len(Order)
        /\ LET k==Order[s.keyAt] IN
           /\ s.eventAt<=Len(Events(k))
           /\ LET event==Events(k)[s.eventAt]
                  committed==event \in {"CommitFirst","Commit","CommitGC"}
                  take==committed /\ ~(Fault="CountFiltered" /\ event="CommitGC")
                        /\ ~(Fault="FirstCommitOnly" /\ s.last.present)
                  actual==IF event="CommitFirst" THEN FirstA ELSE Truth(k)
                  value==IF Fault="FinalEntry" THEN
                            [actual EXCEPT !.next_entry=@-1]
                         ELSE IF Fault="WrongGeneration" THEN
                            [actual EXCEPT !.generation=5]
                         ELSE IF Fault="CountAsPosition" THEN
                            [actual EXCEPT !.next_entry=5]
                         ELSE actual
              IN s'=[s EXCEPT !.eventAt=@+1,
                    !.last=IF take THEN value
                          ELSE IF event="Pending" /\ Fault="AppendTail"
                               THEN IF k=A THEN TailA ELSE TailP ELSE @,
                    !.errorSeen=@ \/ (Scenario="BadSuffix" /\ k=A /\ event="Pending")]
FinishStream == /\ s.phase="Scan" /\ s.keyAt<=Len(Order)
                /\ LET k==Order[s.keyAt] IN
                  /\ s.eventAt>Len(Events(k))
                  /\ s'=[s EXCEPT
                       !.obs[k]=IF Fault="SeedBaseline" /\ Mode="Selected" /\ k=D
                                THEN Position(D,40,2,3) ELSE s.last,
                       !.observed=IF HasProducer(k) /\ ~(Scenario="MissingObservation" /\ k=A)
                                  THEN @ \cup {k} ELSE @,
                       !.finished=@ \cup {k}, !.keyAt=@+1,
                       !.eventAt=1, !.last=NoPosition]
FinishRecovery == /\ s.phase="Scan" /\ s.keyAt>Len(Order)
                  /\ s'=[s EXCEPT
                        !.phase=IF ValidRecovery \/ Fault="IgnoreRecoveryError"
                                THEN "Ready" ELSE "Failed",
                        !.recoverySucceeded=ValidRecovery,
                        !.errorSeen=@ \/ ~ValidRecovery,
                        !.observed=IF Scenario \in {"ConflictingObservation","PartialRescan"}
                                   /\ Fault#"KeepConflictingObservation" THEN {} ELSE @,
                        !.obs[A]=IF Scenario \in {"ConflictingObservation","PartialRescan"}
                                 THEN FirstA ELSE @]
ExposePartial == /\ Fault="PartialRecovery" /\ s.phase="Scan"
                 /\ s.finished # {} /\ s.finished # Names
                 /\ s'=[s EXCEPT !.phase="Ready"]

(* One disturbance abstracts moving the opt-in outside the audited F path.
   Ordinary F execution has continuous runtime admission and no local writes.
   Scope=Generic is never eligible. A same-owner native writer is not excluded
   merely by callback syntax: TrustCallback/AfterCheck demonstrate that gap. *)
Disturb == /\ s.phase="Ready" /\ ~s.disturbed
           /\ \E kind \in {"Call","Commit","Authority","Backing","Cohort","Permit","Native"} :
              s'=[s EXCEPT !.disturbed=TRUE,
                   !.call=IF kind="Call" THEN 1 ELSE @,
                   !.frontier=IF kind="Commit" THEN 1 ELSE @,
                   !.authority=IF kind="Authority" THEN <<9,22>> ELSE @,
                   !.backing=IF kind="Backing" THEN 1 ELSE @,
                   !.cohort=IF kind="Cohort" THEN <<18,17>> ELSE @,
                   !.permit=IF kind="Permit" THEN FALSE ELSE @,
                   !.nativeSuffix=IF kind="Native" THEN 1 ELSE @]
Preflight == /\ s.phase="Ready"
             /\ s'=[s EXCEPT
                  !.phase=IF ~ValidPhysical /\ Fault#"SkipPhysical" THEN "Failed"
                          ELSE IF (s.authority#Base /\ Fault#"IgnoreAuthority")
                               \/ (s.cohort#Cohort /\ Fault#"IgnoreCohort")
                               THEN "Rejected" ELSE "Checked",
                  !.physicalChecked=ValidPhysical,
                  !.authorityChecked=TRUE,
                  !.fast=CanReuse,
                  !.keyAt=1,
                  !.resultNames=IF Fault="OmitEmptyNames" THEN Names \ {C,P}
                                ELSE IF Fault="OmitDischarged" THEN Names \ {D}
                                ELSE IF Fault="InventAnonymous" THEN Names \cup {Maintenance}
                                ELSE Names,
                  !.resultCohort=IF Fault="DropEmptyRegion" /\ Scenario="EmptyRegion"
                                THEN <<17>> ELSE Cohort,
                  !.resultAnonymous=IF Fault="ForgetAnonymous" THEN 0 ELSE Anonymous]
AfterCheck == /\ Fault="AfterCheck" /\ s.phase="Checked" /\ s.nativeSuffix=0
              /\ s'=[s EXCEPT !.nativeSuffix=1]

Consume == /\ s.phase="Checked" /\ s.keyAt<=Len(Order)
           /\ LET k==Order[s.keyAt]
                  missing==k \notin s.observed
                  hit==s.fast /\ (~missing \/ Fault="MissingIsNone")
                  cached==IF missing THEN NoPosition
                          ELSE IF Fault="CollapseRegion" /\ k=B THEN s.obs[A]
                          ELSE IF Fault="RebaseBlock" /\ k=B THEN
                              [s.obs[B] EXCEPT !.block=@+1000]
                          ELSE s.obs[k]
              IN s'=[s EXCEPT !.keyAt=@+1,
                 !.result[k]=IF hit THEN cached ELSE CurrentTruth(k),
                 !.reused=IF hit THEN @ \cup {k} ELSE @,
                 !.replayed=IF hit THEN @ ELSE @ \cup {k},
                 !.replayWork=@+(IF hit THEN 0 ELSE Len(Events(k))),
                 !.badFreshness=@ \/ (hit /\ ~Fresh),
                 !.badRecovery=@ \/ (hit /\ (~s.recoverySucceeded \/ s.errorSeen)),
                 !.badOrigin=@ \/ (hit /\ Scenario="Synthetic"),
                 !.badScope=@ \/ (hit /\ Scope#"FOnly")]
Finish == /\ s.phase="Checked" /\ s.keyAt>Len(Order)
          /\ LET okay==IF Purpose="Validate" /\ ~s.fast THEN SavedFound ELSE TRUE
             IN s'=[s EXCEPT !.phase=IF okay THEN "Done" ELSE "Rejected",
                              !.resultReady=okay]
Next == Read \/ FinishStream \/ FinishRecovery \/ ExposePartial \/ Disturb
        \/ Preflight \/ AfterCheck \/ Consume \/ Finish
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.observed \subseteq All /\ s.reused \subseteq Names
          /\ s.replayed \subseteq Names /\ s.finished \subseteq Names
ExactEndpoints == s.resultReady => \A k \in Names : s.result[k]=CurrentTruth(k)
ExactNames == s.resultReady => s.resultNames=Names
ExactCohort == s.resultReady => s.resultCohort=s.cohort
ExactBaseline == s.resultReady => s.resultBase=s.authority
FrontierPreserved == s.resultReady => s.resultAnonymous=Anonymous /\ s.resultCounts=Counts
FreshOnly == ~s.badFreshness
SuccessfulRecoveryOnly == ~s.badRecovery
AuthenticOnly == ~s.badOrigin
ScopedOnly == ~s.badScope
PreflightPreserved == s.resultReady => s.physicalChecked /\ s.authorityChecked
SavedBoundaryChecked == s.resultReady /\ Purpose="Validate" => SavedFound
WorkSaved == s.resultReady /\ s.reused=Names => s.replayWork=0

Witness == CASE Goal="Reuse" -> s.resultReady /\ s.reused#{} /\ s.replayWork=0
    [] Goal="GenesisDataOnly" -> s.resultReady /\ D \in s.replayed /\ s.result[D]=NoPosition /\ s.replayWork=0
    [] Goal="ProvisionalTail" -> s.resultReady /\ A \in s.reused /\ P \in s.reused /\ s.result[A]=EndA /\ s.result[P]=NoPosition
    [] Goal="Discharged" -> s.resultReady /\ D \in s.reused /\ s.result[D]=NoPosition /\ s.resultAnonymous=3
    [] Goal="RegionalIdentity" -> s.resultReady /\ {A,B} \subseteq s.reused /\ s.result[A]#s.result[B]
    [] Goal="EmptyRegion" -> s.resultReady /\ s.resultCohort=Cohort /\ \A k \in s.resultNames : k[1]=0
    [] Goal="StaleFallback" -> s.resultReady /\ s.disturbed /\ s.reused={} /\ s.replayWork>0
    [] Goal="MissingFallback" -> s.resultReady /\ A \in s.replayed /\ B \in s.reused /\ s.replayWork>0
    [] Goal="SyntheticFallback" -> s.resultReady /\ s.reused={} /\ s.replayWork>0
    [] Goal="GenericFallback" -> s.resultReady /\ s.reused={} /\ Scope="Generic"
    [] Goal="ValidateReplay" -> s.phase="Rejected" /\ s.reused={} /\ s.replayWork>0
    [] Goal="BadSuffix" -> s.phase="Failed" /\ s.errorSeen /\ ~s.recoverySucceeded
    [] Goal="BadPhysical" -> s.phase="Failed" /\ s.recoverySucceeded /\ ~s.physicalChecked
    [] Goal="LastCommit" -> s.resultReady /\ A \in s.reused /\ s.result[A]=EndA /\ s.result[A]#FirstA
    [] Goal="ConflictFallback" -> s.resultReady /\ s.reused={} /\ s.replayWork>0
    [] Goal="NonobjectFreeCommit" -> s.resultReady /\ B \in s.reused /\ s.result[B]=EndB
    [] OTHER -> FALSE
NotWitness == ~Witness
=====================================================================
