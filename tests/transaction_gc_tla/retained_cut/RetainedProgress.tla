------------------------- MODULE RetainedProgress -------------------------
EXTENDS Naturals
CONSTANT Fault
ASSUME Fault \in {"none", "no-latch"}

\* Finite abstraction with arbitrarily many BEGIN/COMMIT/ABORT transitions.
\* Values toggle; there is no attempt/commit quota forcing arrivals to stop.
\* This component checks scheduling, not graph or physical recovery semantics.
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "mark", active |-> FALSE, requested |-> FALSE,
  cursor |-> 0, current |-> 0, eBody |-> 0, ePinned |-> TRUE,
  sealed |-> 0, event |-> "Init"]
Begin ==
  /\ s.phase = "mark" /\ ~s.active
  /\ (~s.requested \/ Fault = "no-latch")
  /\ s' = [s EXCEPT !.active = TRUE, !.event = "Begin"]
Commit ==
  /\ s.active
  /\ s' = [s EXCEPT !.active = FALSE, !.current = 1 - @, !.event = "Commit"]
Abort ==
  /\ s.active
  /\ s' = [s EXCEPT !.active = FALSE, !.event = "Abort"]
TransactionEnds == Commit \/ Abort
Request ==
  /\ s.phase = "mark" /\ ~s.requested
  /\ s' = [s EXCEPT !.requested = TRUE, !.event = "Request"]
GCStep ==
  /\ s.phase = "mark" /\ s.requested /\ ~s.active
  /\ s' = [s EXCEPT !.cursor = @ + 1,
    !.phase = IF s.cursor = 2 THEN "final" ELSE "mark",
    !.requested = (s.cursor = 2), !.event = "GCStep"]
Seal ==
  /\ s.phase = "final" /\ ~s.active
  /\ s' = [s EXCEPT !.sealed = s.current, !.ePinned = FALSE,
    !.phase = "done", !.event = "Seal"]
Next == Begin \/ TransactionEnds \/ Request \/ GCStep \/ Seal
     \/ (s.phase = "done" /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Request) /\ WF_vars(TransactionEnds)
                 /\ WF_vars(GCStep) /\ WF_vars(Seal)
TypeOK == /\ s.phase \in {"mark", "final", "done"}
  /\ s.active \in BOOLEAN /\ s.requested \in BOOLEAN
  /\ s.cursor \in 0..3 /\ s.current \in 0..1
  /\ s.eBody = 0 /\ s.ePinned \in BOOLEAN /\ s.sealed \in 0..1
RetainedView == s.phase # "done" => s.ePinned /\ s.eBody = 0
FinalizationExclusive == s.phase \in {"final", "done"} => ~s.active
LatestValueSealed == s.phase = "done" => s.sealed = s.current
EventuallyFinishes == <>(s.phase = "done")
=============================================================================
