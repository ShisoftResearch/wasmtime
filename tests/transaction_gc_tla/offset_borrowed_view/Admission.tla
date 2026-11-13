----------------------------- MODULE Admission -----------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANTS Fault, Gate
VARIABLE s
vars == <<s>>
Init == s = [atomicOpen |-> TRUE, recovery |-> FALSE,
    pending |-> Gate = "retained", retainedOpen |-> Gate = "retained",
    poisoned |-> FALSE, guard |-> TRUE, epoch |-> 1, viewEpoch |-> 1,
    writer |-> "idle", phase |-> "ready", reads |-> <<>>, count |-> 0,
    accepted |-> FALSE, inflightAfterClose |-> FALSE, repaired |-> FALSE]
CanonicalOpen == ~s.recovery /\ (~s.pending \/ s.retainedOpen)
StartRead == /\ s.phase = "ready" /\ s.count < 2 /\ s.guard
    /\ LET seen == IF Fault = "CacheOpen" THEN TRUE ELSE s.atomicOpen
           accept == seen /\ (~s.poisoned \/ Fault = "IgnorePoison")
       IN s' = [s EXCEPT !.phase = "reading", !.accepted = accept,
           !.reads = Append(@,[valid |-> ~accept \/ (CanonicalOpen
               /\ ~s.poisoned /\ s.epoch = s.viewEpoch), accepted |-> accept])]
FinishRead == /\ s.phase = "reading"
    /\ s' = [s EXCEPT !.phase = "ready", !.count = @ + 1,
        !.inflightAfterClose = @ \/ (s.accepted /\ ~CanonicalOpen)]
CloseLatch == /\ s.writer = "idle"
    /\ s' = [s EXCEPT !.writer = "closing",
        !.atomicOpen = IF Fault = "LateClose" THEN TRUE ELSE FALSE]
CloseCanonical == /\ s.writer = "closing"
    /\ s' = [s EXCEPT !.writer = "closed",
        !.recovery = IF Gate = "recovery" THEN TRUE ELSE @,
        !.pending = IF Gate = "pending" THEN TRUE ELSE @,
        !.retainedOpen = IF Gate = "retained" THEN FALSE ELSE @]
PublishLate == /\ s.writer = "closed" /\ s.atomicOpen
    /\ s' = [s EXCEPT !.atomicOpen = FALSE]
Poison == /\ ~s.poisoned
    /\ s' = [s EXCEPT !.poisoned = TRUE]
ReleaseGuard == /\ s.phase = "ready" /\ s.guard /\ s.count > 0
    /\ s' = [s EXCEPT !.guard = FALSE]
Repair == /\ s.writer = "closed" /\ ~s.repaired
    /\ (~s.guard \/ Fault = "RepairWithGuard") /\ s.phase # "reading"
    /\ s' = [s EXCEPT !.repaired = TRUE, !.epoch = @ + 1,
        !.recovery = FALSE, !.pending = FALSE, !.retainedOpen = FALSE,
        !.writer = "repaired"]
Reopen == /\ s.writer = "repaired" /\ ~s.guard
    /\ s' = [s EXCEPT !.atomicOpen = TRUE, !.writer = "opened"]
Resume == /\ s.writer = "opened" /\ ~s.guard /\ ~s.poisoned
    /\ CanonicalOpen
    /\ s' = [s EXCEPT !.guard = TRUE, !.viewEpoch = s.epoch]
Next == StartRead \/ FinishRead \/ CloseLatch \/ CloseCanonical \/ PublishLate
    \/ Poison \/ ReleaseGuard \/ Repair \/ Reopen \/ Resume
Spec == Init /\ [][Next]_vars
AcceptedUnderOpenGate == \A i \in 1..Len(s.reads) : s.reads[i].valid
NoRepairUnderOldGuard == s.guard => s.epoch = s.viewEpoch
NoAcceptWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].accepted
NoRejectWitness == ~\E i \in 1..Len(s.reads) : ~s.reads[i].accepted
NoInflightFinishWitness == ~s.inflightAfterClose
NoReopenWitness == s.writer # "opened"
=============================================================================
