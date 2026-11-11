---------------------------- MODULE WaitHarness ----------------------------
EXTENDS Naturals, TLC
CONSTANTS Collector, Case, Fault
ASSUME /\ Collector \in {"Retained", "Parallel"}
       /\ Case \in {"Returned", "Outer", "Pressure", "Pinned", "Direct"}
Inc(n) == IF n < 20 THEN n+1 ELSE n
Target == IF Case = "Returned" THEN 2 ELSE 1
VARIABLE s
vars == <<s>>
Init == s = [program |-> "Begin", phase |-> "idle", depth |-> 0,
  rooted |-> FALSE, rawReturn |-> FALSE, scheduled |-> FALSE,
  alive |-> TRUE, read42 |-> FALSE, scopeDropped |-> FALSE,
  calls |-> 0, maintenance |-> 0, cycles |-> 0, requested |-> FALSE,
  pressure |-> Case = "Pressure", pressureHold |-> FALSE,
  refused |-> FALSE, guestWrite |-> FALSE, pin |-> Case = "Pinned",
  generation |-> 1, heldObservations |-> 0, worker |-> 0,
  lastSlices |-> 1, yielded |-> FALSE, badYield |-> FALSE,
  polls |-> 0, failedAssertion |-> FALSE, done |-> FALSE]

Begin == /\ s.program = "Begin"
  /\ s' = [s EXCEPT !.program = IF Case \in {"Returned","Outer"} THEN "Execute" ELSE "Wait",
       !.depth = IF Case \in {"Returned","Outer"} THEN 1 ELSE 0,
       !.requested = Case \in {"Pressure","Pinned","Direct"},
       !.refused = Case = "Pressure"]
Nested == /\ Case = "Outer" /\ s.program = "Execute" /\ s.depth = 1
          /\ s' = [s EXCEPT !.depth = 2, !.program = "Nested"]
NestedReturn == /\ s.program = "Nested" /\ s.depth = 2
                /\ s' = [s EXCEPT !.depth = 1, !.program = "Result"]
Execute == /\ Case = "Returned" /\ s.program = "Execute"
           /\ s' = [s EXCEPT !.rawReturn = TRUE, !.program = "Result"]
Register == /\ s.program = "Result"
            /\ s' = [s EXCEPT !.rooted = Case = "Returned", !.program = "Post"]
Post == /\ s.program = "Post"
        /\ s' = [s EXCEPT !.requested = TRUE, !.scheduled = TRUE,
                  !.calls = 1, !.depth = 0, !.program = "Wait"]

\* Host ticks are bounded. Parallel work is an independent enabled action;
\* arbitrarily many host polls can precede its next step, even under fairness.
Start == /\ s.program = "Wait" /\ s.phase = "idle" /\ s.requested
         /\ s' = [s EXCEPT !.phase = "capture", !.maintenance = Inc(@),
                   !.lastSlices = 1, !.worker = 2, !.requested = FALSE]
Capture == /\ s.program = "Wait" /\ s.phase = "capture"
           /\ s' = [s EXCEPT !.phase = "mark", !.maintenance = Inc(@), !.lastSlices = 1]
Mark == /\ s.program = "Wait" /\ s.phase = "mark"
  /\ s' = [s EXCEPT !.worker = IF Collector = "Retained" /\ s.worker > 0 THEN @-1 ELSE @,
       !.phase = IF s.worker = 0 THEN "seal" ELSE @,
       !.maintenance = Inc(@),
       !.lastSlices = IF Collector = "Parallel" /\ s.worker > 0 THEN 0 ELSE 1,
       !.polls = IF s.polls < 3 THEN @+1 ELSE @]
Worker == /\ Collector = "Parallel" /\ s.phase = "mark" /\ s.worker > 0
          /\ s' = [s EXCEPT !.worker = @-1]
Seal == /\ s.program = "Wait" /\ s.phase = "seal"
        /\ s' = [s EXCEPT !.phase = "reclaim", !.maintenance = Inc(@), !.lastSlices = 1]
PinnedPoll == /\ s.program = "Wait" /\ s.phase = "reclaim" /\ s.pin
              /\ s.heldObservations < 3
              /\ s' = [s EXCEPT !.heldObservations = @+1,
                        !.maintenance = Inc(@), !.lastSlices = 1]
Reclaim == /\ s.program = "Wait" /\ s.phase = "reclaim" /\ ~s.pin
           /\ s' = [s EXCEPT !.phase = "idle", !.cycles = @+1,
                !.generation = 2, !.maintenance = Inc(@), !.lastSlices = 1,
                !.pressureHold = s.pressure]
Host == Start \/ Capture \/ Mark \/ Seal \/ PinnedPoll \/ Reclaim

Yield == /\ s.program = "Wait" /\ s.lastSlices = 0 /\ ~s.yielded
         /\ s' = [s EXCEPT !.yielded = TRUE]
Unpin == /\ s.program = "Wait" /\ s.pin /\ s.heldObservations = 3
         /\ s' = [s EXCEPT !.pin = FALSE]
NextCycle == /\ s.program = "Wait" /\ Case = "Returned" /\ s.phase = "idle"
             /\ s.cycles = 1 /\ ~s.requested
             /\ s' = [s EXCEPT !.requested = TRUE]
Finish == /\ s.program = "Wait" /\ s.phase = "idle" /\ s.cycles = Target
          /\ s' = [s EXCEPT !.program = IF Case = "Pressure" THEN "HoldCheck" ELSE "Done",
               !.read42 = Case = "Returned" /\ s.alive /\ s.rooted,
               !.scopeDropped = Case = "Returned", !.done = Case # "Pressure"]
HoldCheck == /\ s.program = "HoldCheck" /\ s.pressureHold /\ s.refused /\ s.calls = 0
             /\ s' = [s EXCEPT !.program = "Relief"]
Relief == /\ s.program = "Relief"
          /\ s' = [s EXCEPT !.pressure = FALSE, !.pressureHold = FALSE,
                    !.calls = 1, !.done = TRUE, !.program = "Done"]
Program == Begin \/ Nested \/ NestedReturn \/ Execute \/ Register \/ Post
           \/ Unpin \/ NextCycle \/ Finish \/ HoldCheck \/ Relief

\* Deliberate test-assumption failures, not native implementation faults.
Immediate == /\ Fault = "Immediate" /\ s.program = "Wait" /\ s.cycles < Target
             /\ s' = [s EXCEPT !.failedAssertion = TRUE]
Quota == /\ Fault = "Quota" /\ s.program = "Wait" /\ s.polls = 3 /\ s.worker > 0
         /\ s' = [s EXCEPT !.failedAssertion = TRUE]
\* Deliberate production faults to ensure the corrected harness keeps meaning.
BadNested == /\ Fault = "Nested" /\ s.depth = 2
             /\ s' = [s EXCEPT !.maintenance = Inc(@)]
BadExport == /\ Fault = "ExportOrder" /\ s.program = "Result" /\ Case = "Returned"
             /\ s' = [s EXCEPT !.scheduled = TRUE, !.program = "Post"]
BadPressure == /\ Fault = "PressureGuest" /\ s.pressure
               /\ s' = [s EXCEPT !.guestWrite = TRUE]
BadPin == /\ Fault = "PinnedRetire" /\ s.pin /\ s.phase = "reclaim"
          /\ s' = [s EXCEPT !.generation = 2]
BadLifetime == /\ Fault = "LostRoot" /\ s.rooted /\ ~s.scopeDropped
               /\ s' = [s EXCEPT !.alive = FALSE]
BadYield == /\ Fault = "ProductiveSleep" /\ s.program = "Wait" /\ s.lastSlices > 0
            /\ s' = [s EXCEPT !.badYield = TRUE]
Next == Program \/ Host \/ Worker \/ Yield \/ Immediate \/ Quota \/ BadNested
        \/ BadExport \/ BadPressure \/ BadPin \/ BadLifetime \/ BadYield
Spec == Init /\ [][Next]_vars /\ WF_vars(Program) /\ WF_vars(Host) /\ WF_vars(Worker)
TypeOK == /\ s.cycles \in 0..Target /\ s.worker \in 0..2
          /\ s.heldObservations \in 0..3 /\ s.depth \in 0..2
OuterOnly == s.depth = 2 => s.maintenance = 0 /\ s.calls = 0
ExportBeforeScheduling == Case = "Returned" /\ s.scheduled => s.rooted
ReferenceLifetime == s.rooted /\ ~s.scopeDropped => s.alive
PinnedPhysical == s.pin => s.generation = 1 /\ s.cycles = 0
PressureBeforeGuest == ~s.guestWrite
HarnessPassed == ~s.failedAssertion
WaitPolicy == ~s.badYield
SemanticDone == s.done => s.cycles = Target
                /\ (Case = "Returned" => s.read42)
                /\ (Case = "Pinned" => s.heldObservations = 3 /\ ~s.pin)
                /\ (Case = "Outer" => s.calls = 1)
EventuallyDone == <>s.done
WitnessAsyncReturn == ~(s.program = "Wait" /\ s.calls = 1 /\ s.cycles = 0
                        /\ s.phase = "mark" /\ s.worker > 0 /\ s.rooted)
WitnessFairWait == ~(s.done /\ s.yielded /\ s.cycles = Target)
WitnessPinned == ~(s.pin /\ s.heldObservations = 3 /\ s.cycles = 0)
WitnessPressureHold == ~(s.program = "HoldCheck" /\ s.refused /\ s.calls = 0
                         /\ s.cycles = 1 /\ s.pressureHold)
=============================================================================
