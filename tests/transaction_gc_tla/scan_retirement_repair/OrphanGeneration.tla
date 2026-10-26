--------------------------- MODULE OrphanGeneration ---------------------------
EXTENDS Naturals
CONSTANTS Generation, Fault
ASSUME Generation \in 0..2
ASSUME Fault \in {"none","ResetGeneration","EarlyOrphan","SkipCleanupFence"}
VARIABLE s
vars == <<s>>
Init == s = [ramState |-> "A", diskState |-> "A", ramGen |-> Generation,
  diskGen |-> Generation, phase |-> "validate", crashes |-> 0,
  preflightOK |-> FALSE, repairFenced |-> FALSE, rebuilt |-> FALSE,
  cleanupWritten |-> FALSE, cleanupFenced |-> FALSE, reused |-> FALSE,
  admitted |-> FALSE, done |-> FALSE]
Preflight == /\ s.phase = "validate"
  /\ s' = [s EXCEPT !.preflightOK = TRUE, !.phase = "repairFence"]
RepairFence == /\ s.phase = "repairFence"
  /\ s' = [s EXCEPT !.repairFenced = TRUE, !.phase = "rebuild"]
Rebuild == /\ s.phase = "rebuild"
  /\ s' = [s EXCEPT !.rebuilt = TRUE,
       !.phase = IF s.diskState = "F" THEN "cleanupFence" ELSE "orphan"]
Cleanup ==
  /\ (s.phase = "orphan" \/ (Fault = "EarlyOrphan" /\ s.phase = "validate"))
  /\ s' = [s EXCEPT !.ramState = "F",
       !.ramGen = IF Fault = "ResetGeneration" THEN 0 ELSE @,
       !.cleanupWritten = TRUE, !.phase = "cleanupFence"]
Persist == /\ (s.ramState # s.diskState \/ s.ramGen # s.diskGen)
  /\ s' = [s EXCEPT !.diskState = s.ramState, !.diskGen = s.ramGen]
CleanupFence ==
  /\ s.phase = "cleanupFence"
  /\ ((s.ramState = s.diskState /\ s.ramGen = s.diskGen) \/ Fault = "SkipCleanupFence")
  /\ s' = [s EXCEPT !.cleanupFenced = Fault # "SkipCleanupFence", !.phase = "reuse"]
Reuse == /\ s.phase = "reuse"
  /\ s' = [s EXCEPT !.ramState = "A", !.reused = TRUE, !.phase = "publish"]
Publish == /\ s.phase = "publish" /\ s.ramState = s.diskState /\ s.ramGen = s.diskGen
  /\ s' = [s EXCEPT !.admitted = TRUE, !.done = TRUE, !.phase = "done"]
Crash == /\ s.crashes < 2 /\ ~s.done
  /\ s' = [s EXCEPT !.ramState = s.diskState, !.ramGen = s.diskGen, !.phase = "validate",
       !.crashes = @+1, !.preflightOK = FALSE, !.repairFenced = FALSE, !.rebuilt = FALSE,
       !.cleanupWritten = FALSE, !.cleanupFenced = FALSE, !.reused = FALSE]
Step == Preflight \/ RepairFence \/ Rebuild \/ Cleanup \/ Persist \/ CleanupFence \/ Reuse \/ Publish
Spec == Init /\ [][Step \/ Crash]_vars
FairSpec == Spec /\ WF_vars(Step)
EventuallyComplete == <>s.done
TypeOK == /\ s.crashes \in 0..2 /\ s.ramGen \in 0..2 /\ s.diskGen \in 0..2
  /\ s.ramState \in {"A","F"} /\ s.diskState \in {"A","F"}
OrphanAfterRepair == s.cleanupWritten => s.preflightOK /\ s.repairFenced /\ s.rebuilt
OrphanGenerationPreserved == s.ramGen = Generation /\ s.diskGen = Generation
ReuseAfterCleanupFence == s.reused => s.cleanupFenced /\ s.repairFenced /\ s.rebuilt
NoOldReferenceAlias == Generation > 0 /\ s.reused => s.ramGen # Generation-1
AdmissionAfterRepair == s.admitted => s.reused /\ s.preflightOK /\ s.repairFenced /\ s.cleanupFenced
NoPreservedOrphanWitness == ~(s.done /\ s.crashes = 2 /\ Generation = 1 /\ s.diskGen = 1 /\ s.diskState = "A")
=============================================================================
