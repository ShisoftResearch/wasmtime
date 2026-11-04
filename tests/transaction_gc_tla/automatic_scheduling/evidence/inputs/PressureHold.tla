-------------------------- MODULE PressureHold --------------------------
EXTENDS Naturals
CONSTANTS Fault, Scenario, ProbeEvery
ASSUME /\ Fault \in {"none", "completed-only", "repeat-on-hold", "stale-completion"}
       /\ Scenario \in {"steady", "change", "free", "manual", "crash"}
       /\ ProbeEvery \in 1..3
\* Begins at pressured GC completion. Geometry 0 was the pre-cycle sample;
\* geometry 1 includes that cycle's own reclamation, still below watermark.
\* External resource changes/reconfiguration are abstract environment actions.
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "completion", pc |-> "between", geometry |-> 1,
  observed |-> 0, low |-> TRUE, pressure |-> TRUE, hold |-> FALSE,
  age |-> 0, kind |-> "poll", changed |-> FALSE, reset |-> FALSE,
  crashed |-> FALSE, retryPermit |-> FALSE, spurious |-> FALSE,
  event |-> "Init"]
CompletionSample ==
  /\ s.phase = "completion"
  /\ s' = [s EXCEPT !.phase = "held", !.hold = s.low,
       !.pressure = s.low, !.age = 0,
       !.observed = IF Fault = "stale-completion" THEN @ ELSE s.geometry,
       !.event = "ForcedCompletionSample"]
Attempt ==
  /\ s.phase = "held" /\ s.pc = "between"
  /\ \E kind \in {"entry", "poll"}:
       LET age == IF Fault = "completed-only" THEN s.age
                  ELSE IF s.age < ProbeEvery THEN s.age + 1 ELSE s.age
       IN s' = [s EXCEPT !.kind = kind, !.age = age,
            !.pc = IF age >= ProbeEvery THEN "probe" ELSE "decide",
            !.event = IF kind = "entry" THEN "EntryAttempt" ELSE "PollAttempt"]
Probe ==
  /\ s.phase = "held" /\ s.pc = "probe"
  /\ s' = [s EXCEPT !.observed = s.geometry, !.pressure = s.low,
       !.hold = @ /\ s.low /\ s.geometry = s.observed,
       !.age = 0, !.pc = "decide", !.event = "Probe"]
Refuse ==
  /\ s.phase = "held" /\ s.pc = "decide" /\ s.hold
  /\ Fault # "repeat-on-hold"
  /\ s' = [s EXCEPT !.pc = "between",
       !.event = IF s.kind = "entry" THEN "RefuseBeforeGuest" ELSE "PollHeld"]
Retry ==
  /\ s.phase = "held" /\ s.pc = "decide" /\ s.pressure
  /\ (~s.hold \/ Fault = "repeat-on-hold")
  /\ s' = [s EXCEPT !.phase = "retried", !.spurious = ~s.retryPermit,
       !.event = "StartNewCycle"]
Ready ==
  /\ s.phase = "held" /\ s.pc = "decide" /\ ~s.pressure /\ ~s.hold
  /\ s' = [s EXCEPT !.phase = "released", !.event = "AdmissionReady"]
ResourceChange ==
  /\ s.phase = "held" /\ Scenario \in {"change", "free"} /\ ~s.changed
  /\ s' = [s EXCEPT !.geometry = 2, !.low = Scenario # "free",
       !.changed = TRUE, !.retryPermit = TRUE, !.event = "ResourceChange"]
ManualRetry ==
  /\ s.phase = "held" /\ Scenario = "manual" /\ ~s.reset
  /\ \E reason \in {"ExplicitRequest", "Reconfigure"}:
       s' = [s EXCEPT !.hold = FALSE, !.reset = TRUE, !.retryPermit = TRUE,
            !.age = IF reason = "Reconfigure" THEN ProbeEvery ELSE @,
            !.pc = IF reason = "Reconfigure" THEN "between" ELSE @,
            !.pressure = IF reason = "Reconfigure" THEN FALSE ELSE @,
            !.observed = IF reason = "Reconfigure" THEN 0 ELSE @,
            !.event = reason]
Crash ==
  /\ s.phase = "held" /\ Scenario = "crash" /\ ~s.crashed
  /\ s' = [s EXCEPT !.phase = "down", !.crashed = TRUE,
       !.hold = FALSE, !.pressure = FALSE, !.observed = 0,
       !.age = 0, !.pc = "between", !.event = "Crash"]
Recover ==
  /\ s.phase = "down"
  /\ s' = [s EXCEPT !.phase = "held", !.age = ProbeEvery,
       !.retryPermit = TRUE, !.event = "RecoverForceProbe"]
Environment == ResourceChange \/ ManualRetry \/ Crash
Decision == Refuse \/ Retry \/ Ready
Next == CompletionSample \/ Attempt \/ Probe \/ Decision \/ Environment \/ Recover
     \/ (s.phase \in {"released", "retried"} /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(CompletionSample) /\ WF_vars(Attempt)
  /\ WF_vars(Probe) /\ WF_vars(Decision) /\ WF_vars(Environment) /\ WF_vars(Recover)
TypeOK == /\ s.phase \in {"completion", "held", "released", "retried", "down"}
  /\ s.pc \in {"between", "probe", "decide"} /\ s.age \in 0..ProbeEvery
  /\ s.geometry \in 1..2 /\ s.observed \in 0..2
  /\ s.kind \in {"entry", "poll"}
NoUnchangedCycle == ~s.spurious
ReadyAfterObservation == s.phase = "released" => ~s.pressure /\ ~s.hold /\ s.observed = s.geometry
SteadyHold == Scenario = "steady" /\ Fault = "none" /\ s.phase = "held" => s.hold
ReleaseProgress == <>(s.phase \in {"released", "retried"})
=============================================================================
