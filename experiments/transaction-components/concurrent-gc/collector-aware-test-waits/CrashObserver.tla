--------------------------- MODULE CrashObserver ---------------------------
EXTENDS Naturals, TLC
CONSTANTS Collector, Cut, Reused, Fault
ASSUME /\ Collector \in {"Retained", "Parallel"}
       /\ Cut \in {"Automatic", "BeforeSeal", "AfterSeal"}
       /\ Reused \in BOOLEAN
OldHead == IF Reused THEN 1 ELSE 0
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "capture", appCommitted |-> TRUE, value |-> 500,
  epoch |-> 2, manifestEpoch |-> 0, committed |-> FALSE, pageValid |-> FALSE,
  publication |-> FALSE, complete |-> FALSE, carriers |-> 0, head |-> OldHead,
  selectedWitness |-> OldHead, exited |-> FALSE, recovered |-> FALSE,
  readValue |-> 0, alias |-> FALSE]
Capture == /\ s.phase = "capture"
           /\ s' = [s EXCEPT !.phase = "mark"]
PublishE == /\ s.phase = "mark"
  /\ s' = [s EXCEPT !.phase = IF Collector = "Parallel" THEN "seal" ELSE "mark-checkpoint",
       !.manifestEpoch = s.epoch, !.committed = TRUE, !.pageValid = TRUE,
       !.publication = TRUE]
Carrier == /\ s.phase \in {"seal","mark-checkpoint"}
           /\ s' = [s EXCEPT !.carriers = 1, !.phase = "carrier"]
CommitSeal == /\ s.phase = "carrier"
              /\ s' = [s EXCEPT !.head = OldHead+1, !.selectedWitness = OldHead+1,
                        !.phase = "reclaim"]
MatchesPhase == IF Fault = "RetainedPhaseOnly" THEN s.phase = "mark-checkpoint"
                ELSE s.phase \in {"mark-checkpoint","seal"}
AutomaticTarget == /\ s.appCommitted /\ s.publication /\ ~s.complete
                   /\ MatchesPhase
                   /\ (s.committed \/ Fault = "NoLP")
                   /\ (s.pageValid \/ Fault = "NoReadback")
                   /\ (s.manifestEpoch = s.epoch \/ Fault = "WrongEpoch")
BeforeTarget == s.carriers > 0 /\ s.head = OldHead
AfterTarget == s.head # OldHead
Target == IF Cut = "Automatic" THEN AutomaticTarget
          ELSE IF Cut = "BeforeSeal" THEN BeforeTarget ELSE AfterTarget
Exit == /\ ~s.exited /\ Target
        /\ s' = [s EXCEPT !.exited = TRUE]
Reopen == /\ s.exited /\ ~s.recovered
          /\ s' = [s EXCEPT !.recovered = TRUE, !.readValue = s.value, !.alias = TRUE]
FakeLP == /\ Fault = "NoLP" /\ s.phase = "capture"
          /\ s' = [s EXCEPT !.phase = "seal", !.publication = TRUE,
                    !.manifestEpoch = s.epoch, !.pageValid = TRUE]
BadPage == /\ Fault = "NoReadback" /\ s.phase = "capture"
           /\ s' = [s EXCEPT !.phase = "seal", !.publication = TRUE,
                     !.manifestEpoch = s.epoch, !.committed = TRUE]
OldManifest == /\ Fault = "WrongEpoch" /\ s.phase = "capture"
               /\ s' = [s EXCEPT !.phase = "seal", !.publication = TRUE,
                         !.manifestEpoch = 1, !.committed = TRUE, !.pageValid = TRUE]
Advance == ~s.exited /\ (Capture \/ PublishE \/ Carrier \/ CommitSeal)
Next == Advance \/ Exit \/ Reopen \/ FakeLP \/ BadPage \/ OldManifest
\* Observation happens at EACH host boundary before the next advancing call.
\* This priority is the test harness inspecting returned reports, not a new
\* production scheduling guarantee. It prevents skipping a genuine crash cut.
ObservedNext == IF ~s.exited /\ Target THEN Exit ELSE Next
Spec == Init /\ [][ObservedNext]_vars /\ WF_vars(Advance) /\ WF_vars(Exit) /\ WF_vars(Reopen)
ActualAutomaticCut == s.exited /\ Cut = "Automatic" =>
                       s.appCommitted /\ s.publication /\ ~s.complete
                       /\ s.committed /\ s.pageValid /\ s.manifestEpoch = s.epoch
BeforeMeaning == s.exited /\ Cut = "BeforeSeal" =>
                    s.carriers > 0 /\ s.head = OldHead /\ s.selectedWitness = OldHead
AfterMeaning == s.exited /\ Cut = "AfterSeal" =>
                   s.head = OldHead+1 /\ s.selectedWitness = OldHead+1
RecoveryMeaning == s.recovered => s.readValue = 500 /\ s.alias
EventuallyRecovered == <>s.recovered
WitnessSeal == ~(s.exited /\ s.phase = "seal" /\ s.committed /\ s.pageValid)
WitnessBefore == ~(s.recovered /\ s.head = OldHead /\ s.carriers = 1)
WitnessAfter == ~(s.recovered /\ s.head = OldHead+1)
WitnessRetainedMiss == ~(Collector = "Parallel" /\ s.phase = "reclaim"
                         /\ ~s.exited /\ s.committed /\ s.pageValid)
=============================================================================
