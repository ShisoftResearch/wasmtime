-------------------------- MODULE SpacePolicy --------------------------
EXTENDS Naturals, Sequences
CONSTANTS Policy, Capacity, Watermark, SampleEvery, Period, Scenario, Fault, Pins, Fragmented
ASSUME /\ Policy \in {"periodic", "advisory", "gated"}
       /\ Fault \in {"none", "overallocate", "early-reclaim", "ignore-pin"}
       /\ Capacity \in 4..20 /\ Watermark \in 0..Capacity
       /\ SampleEvery \in 1..3 /\ Period \in 1..3 /\ Pins \in BOOLEAN
       /\ Fragmented \in BOOLEAN
Demands == CASE Scenario = "unit" -> <<1, 1, 1>>
             [] Scenario = "burst" -> <<4, 1, 1>>
             [] Scenario = "sampling-gap" -> <<2, 2, 1>>
             [] Scenario = "reads" -> <<0, 0, 0>>
             [] OTHER -> <<1, 1, 1>>
Live == 2
\* Exact requests for THIS FINITE IMAGE, not a proposed native reserve bound.
\* A request must fit before publication releases the previous checkpoint.
Request(stage) == CASE stage = 1 -> 2 [] stage = 2 -> 1
                      [] stage \in {3, 4} -> 2 [] OTHER -> 0
\* Saturated ghost telemetry keeps arbitrarily delayed pin release finite.
\* All cost witnesses have no pins and stay strictly below this ceiling.
BumpSample(n) == IF n < 30 THEN n + 1 ELSE n
VARIABLE s
vars == <<s>>
Free == Capacity - s.used
Fits == Free >= Request(s.stage) /\ (~Fragmented \/ Request(s.stage) <= 1)
AppFits == Demands[s.i] <= Free /\ (~Fragmented \/ Demands[s.i] <= 1)
Closed == s.stage \in {1, 4, 5}
Gate == Policy = "gated" /\ s.pressure
Need == s.stage > 0 \/ s.due
PreRequired == Closed \/ Gate \/ s.due \/ s.i > Len(Demands)
CanStep == s.pc \in {"pre", "auto"} /\ s.budget = 1 /\ Need
           /\ (s.pc = "auto" \/ PreRequired) /\ ~s.blocked
Init == s = [i |-> 1, pc |-> "observe", stage |-> 0, due |-> FALSE,
  pressure |-> FALSE, budget |-> 1, used |-> 3, checkpoint |-> 0,
  pinned |-> Pins, pinPresent |-> Pins, blocked |-> FALSE,
  status |-> "ready", committed |-> 0, refused |-> 0,
  samples |-> 0, starts |-> 0, writes |-> 0, allocated |-> 0,
  retired |-> 0, cycles |-> 0, peak |-> 3, earlyRetire |-> FALSE,
  pinnedSeen |-> FALSE, sinceProbe |-> SampleEvery, sinceCycle |-> 0,
  event |-> "Init"]

ObserveBefore ==
  /\ s.pc = "observe"
  /\ LET age == IF s.sinceProbe < SampleEvery THEN s.sinceProbe + 1 ELSE s.sinceProbe
         sample == Policy # "periodic" /\ age >= SampleEvery
         low == IF sample THEN Free <= Watermark ELSE s.pressure
     IN s' = [s EXCEPT !.samples = IF sample THEN BumpSample(@) ELSE @,
       !.sinceProbe = IF sample THEN 0 ELSE age, !.pressure = low,
       !.due = @ \/ (s.stage = 0 /\ low), !.pc = "pre",
       !.event = IF sample THEN "SampleBefore" ELSE "BoundaryCheck"]

Enter ==
  /\ s.pc = "pre" /\ s.i <= Len(Demands) /\ ~s.blocked
  /\ ~Closed /\ ~Gate /\ ~(s.due /\ s.budget = 1)
  /\ s' = [s EXCEPT !.pc = "allocate", !.event = "Enter"]
Allocate ==
  /\ s.pc = "allocate" /\ AppFits
  /\ s' = [s EXCEPT !.used = @ + Demands[s.i], !.committed = @ + 1,
       !.peak = IF s.used + Demands[s.i] > @ THEN s.used + Demands[s.i] ELSE @,
       !.pc = "after", !.budget = 1, !.event = "AppCommit"]
AllocatorRefusal ==
  /\ s.pc = "allocate" /\ ~AppFits
  /\ s' = [s EXCEPT !.refused = @ + 1, !.pc = "after", !.budget = 1,
       !.event = "AllocatorRefusalBeforeCommit"]
SampleAndTrigger ==
  /\ s.pc = "after"
  /\ s' = [s EXCEPT !.sinceCycle = @ + 1,
       !.due = @ \/ s.sinceCycle + 1 >= Period,
       !.pc = "auto", !.event = "AfterCallPeriodicCheck"]
Start ==
  /\ CanStep /\ s.stage = 0 /\ s.due
  /\ s' = [s EXCEPT !.stage = 1, !.due = FALSE, !.budget = 0,
       !.starts = @ + 1, !.event = "StartCapture"]
WriteCheckpoint ==
  /\ CanStep /\ s.stage \in 1..4
  /\ Fits \/ Fault = "overallocate"
  /\ LET allocatedNow == s.used + Request(s.stage)
     IN s' = [s EXCEPT !.used = allocatedNow - s.checkpoint,
       !.checkpoint = Request(s.stage), !.stage = @ + 1, !.budget = 0,
       !.writes = @ + 1, !.allocated = @ + Request(s.stage),
       !.retired = @ + s.checkpoint,
       !.peak = IF allocatedNow > @ THEN allocatedNow ELSE @,
       !.event = "Checkpoint"]
NoSpace ==
  /\ CanStep /\ s.stage \in 1..4 /\ ~Fits
  /\ Fault # "overallocate" /\ Fault # "early-reclaim"
  /\ s' = [s EXCEPT !.blocked = TRUE, !.status = "checkpoint-space",
       !.budget = 0, !.event = "CheckpointSpaceBackpressure"]
EarlyReclaim ==
  /\ CanStep /\ s.stage \in 1..4 /\ Free < Request(s.stage)
  /\ Fault = "early-reclaim"
  /\ s' = [s EXCEPT !.earlyRetire = TRUE, !.used = Live + s.checkpoint,
       !.event = "DeleteProtectedSourcesForHeadroom"]
PinnedBackpressure ==
  /\ CanStep /\ s.stage = 5 /\ s.pinned /\ Fault # "ignore-pin"
  /\ s' = [s EXCEPT !.budget = 0, !.pinnedSeen = TRUE,
       !.status = "pinned", !.event = "PinnedBackpressure"]
Clean ==
  /\ CanStep /\ s.stage = 5 /\ (~s.pinned \/ Fault = "ignore-pin")
  /\ LET stillLow == s.pressure /\ Capacity - Live - s.checkpoint <= Watermark
     IN s' = [s EXCEPT !.retired = @ + s.used - Live - s.checkpoint,
       !.used = Live + s.checkpoint, !.pinPresent = FALSE,
       !.stage = 0, !.cycles = @ + 1, !.pressure = stillLow, !.due = FALSE,
       !.sinceCycle = 0, !.samples = IF s.pressure THEN BumpSample(@) ELSE @,
       !.sinceProbe = IF s.pressure THEN 0 ELSE @, !.blocked = stillLow,
       !.budget = 0, !.status = IF stillLow THEN "watermark-unrecovered" ELSE "ready",
       !.event = "Completed"]
ReleasePin ==
  /\ s.pinned
  /\ s' = [s EXCEPT !.pinned = FALSE, !.status = "ready", !.event = "ReleasePin"]
FinishPost ==
  /\ s.pc = "auto" /\ (~Need \/ s.budget = 0 \/ s.blocked)
  /\ s' = [s EXCEPT !.i = @ + 1, !.pc = "observe", !.budget = 1,
       !.event = "ReturnCommittedResultUnchanged"]
Refuse ==
  /\ s.pc = "pre" /\ s.i <= Len(Demands)
  /\ s.blocked \/ ((Closed \/ Gate) /\ s.budget = 0)
  /\ s' = [s EXCEPT !.i = @ + 1, !.refused = @ + 1, !.budget = 1, !.pc = "observe",
       !.event = "MaintenanceRefusalBeforeGuest"]
Poll ==
  /\ s.pc = "pre" /\ s.i > Len(Demands) /\ Need /\ s.budget = 0 /\ ~s.blocked
  /\ s' = [s EXCEPT !.budget = 1, !.pc = "observe", !.event = "HostPoll"]
Maintenance == Start \/ WriteCheckpoint \/ NoSpace \/ EarlyReclaim
               \/ PinnedBackpressure \/ Clean
Done == s.pc = "pre" /\ s.i > Len(Demands) /\ (~Need \/ s.blocked)
Next == ObserveBefore \/ Enter \/ Allocate \/ AllocatorRefusal \/ SampleAndTrigger
     \/ Maintenance \/ FinishPost \/ Refuse \/ Poll \/ ReleasePin
     \/ (Done /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Enter) /\ WF_vars(Allocate) /\ WF_vars(AllocatorRefusal)
  /\ WF_vars(ObserveBefore) /\ WF_vars(SampleAndTrigger) /\ WF_vars(Maintenance) /\ WF_vars(FinishPost)
  /\ WF_vars(Refuse) /\ WF_vars(Poll) /\ WF_vars(ReleasePin)
TypeOK == /\ s.i \in 1..(Len(Demands) + 1) /\ s.stage \in 0..5
  /\ s.budget \in 0..1 /\ s.checkpoint \in 0..2
  /\ s.pc \in {"observe", "pre", "allocate", "after", "auto"}
  /\ s.committed \in 0..3 /\ s.refused \in 0..3
  /\ s.starts <= 3 /\ s.samples <= 30 /\ s.writes <= 12
PhysicalBounds == s.used <= Capacity /\ s.peak <= Capacity
ProtectedUntilF == ~s.earlyRetire
PinnedPreserved == s.pinned => s.pinPresent
AccountedOffers == s.committed + s.refused <= Len(Demands)
OffersResolve == <>(s.committed + s.refused = Len(Demands))
MaintenanceDisposition == <>Done
Completes == <>(s.cycles > 0)
NoExhaustion == ~s.blocked
NoPersistentPressure == s.status # "watermark-unrecovered"
NoPinnedWitness == ~s.pinnedSeen
NoTerminalWitness == ~Done
=============================================================================
