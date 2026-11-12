----------------------------- MODULE Segment -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, Budget, MaxSegments, SnapshotActive, Boundary, EscapePin,
          RootsSupported, OtherActive, InitialIntent
EmptyCap == [valid |-> FALSE, serial |-> 0, epoch |-> 0, generation |-> 0,
             backend |-> 0, owner |-> 0, raw |-> 0]
RootClasses == {"stack", "host", "workspace", "E", "pending", "result"}
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "idle", guard |-> FALSE, serial |-> 0, units |-> 0,
    epoch |-> 1, generation |-> 1, backend |-> 1, owner |-> 1,
    rootGeneration |-> 1, rootsPublished |-> FALSE, rootsComplete |-> FALSE,
    cap |-> EmptyCap, map |-> 1, usedMap |-> 0, bytes |-> FALSE,
    remapped |-> FALSE, moved |-> FALSE, rebound |-> FALSE,
    requested |-> FALSE, savedArgEpoch |-> 0, argumentEpoch |-> 0,
    pin |-> EscapePin, reused |-> FALSE, moveWithSnapshot |-> FALSE,
    traceWhileActive |-> FALSE, reads |-> <<>>, exits |-> <<>>,
    requestedRaw |-> 1, switchedRaw |-> FALSE, publishedRoots |-> {},
    otherGuard |-> OtherActive, movedWithOther |-> FALSE,
    intent |-> InitialIntent, admittedWithIntent |-> FALSE, entryRejected |-> FALSE,
    movedWithoutRoots |-> FALSE]

Enter == /\ s.phase \in {"idle","parked"} /\ s.serial < MaxSegments
    /\ (s.phase = "idle" \/ Boundary # "trap")
    /\ (~s.intent \/ Fault = "IgnoreSourceIntent")
    /\ s' = [s EXCEPT !.phase = "run", !.guard = TRUE, !.serial = @ + 1,
        !.units = 0, !.requested = FALSE, !.rootsPublished = FALSE,
        !.rootsComplete = FALSE,
        !.publishedRoots = {},
        !.admittedWithIntent = s.intent,
        !.cap = IF Fault = "KeepCapability" THEN s.cap ELSE EmptyCap]
RefuseIntent == /\ s.phase \in {"idle","parked"} /\ s.serial < MaxSegments
    /\ s.intent /\ Fault # "IgnoreSourceIntent"
    /\ s' = [s EXCEPT !.phase = "blocked", !.entryRejected = TRUE]
ReconcileIntent == /\ ~s.guard /\ s.intent
    /\ s' = [s EXCEPT !.intent = FALSE,
        !.phase = IF s.phase = "blocked" THEN "idle" ELSE s.phase]
Resolve == /\ s.phase = "run" /\ ~s.requested /\ s.units < Budget
    /\ (~s.cap.valid \/ s.cap.raw # s.requestedRaw)
    /\ s.rootGeneration = s.generation
    /\ s' = [s EXCEPT !.cap = [valid |-> TRUE, serial |-> s.serial,
        epoch |-> s.epoch, generation |-> s.generation,
        backend |-> s.backend, owner |-> s.owner, raw |-> s.requestedRaw]]
FormArgument == /\ s.phase = "run" /\ ~s.requested /\ s.cap.valid
    /\ (s.units < Budget \/ Fault = "IgnoreBudget")
    /\ (s.cap.raw = s.requestedRaw \/ Fault = "IgnoreRawAnchor")
    /\ s' = [s EXCEPT !.phase = "lock",
        !.argumentEpoch = IF Fault = "ArgumentBeforePoll" /\ s.savedArgEpoch # 0
                         THEN s.savedArgEpoch ELSE s.epoch]
LockBytes == /\ s.phase = "lock"
    /\ s' = [s EXCEPT !.phase = "copy", !.bytes = TRUE,
        !.usedMap = IF Fault = "CachedPointer" THEN 1 ELSE s.map]
CapMatches == s.cap.valid /\ s.cap.serial = s.serial
    /\ s.cap.epoch = s.epoch /\ s.cap.generation = s.generation
    /\ s.cap.backend = s.backend /\ s.cap.owner = s.owner
    /\ s.cap.raw = s.requestedRaw
Copy == /\ s.phase = "copy"
    /\ s' = [s EXCEPT !.phase = "unlock", !.units = @ + 1,
        !.reads = Append(@, [protected |-> s.guard /\ CapMatches,
            mapped |-> s.bytes /\ s.usedMap = s.map,
            freshArgument |-> s.argumentEpoch = s.epoch,
            reusedCap |-> s.units > 0, serial |-> s.serial,
            epoch |-> s.epoch])]
Unlock == /\ s.phase = "unlock"
    /\ s' = [s EXCEPT !.phase = "run", !.bytes = FALSE]
Request == /\ s.phase = "run" /\ ~s.requested /\ s.units > 0
    /\ s' = [s EXCEPT !.requested = TRUE,
        !.savedArgEpoch = IF Fault = "ArgumentBeforePoll" THEN s.epoch ELSE 0]
Invalidate == /\ s.phase = "run" /\ s.requested
    /\ s' = [s EXCEPT !.phase = "publish",
        !.cap = IF Fault = "KeepCapability" THEN s.cap ELSE EmptyCap]
PublishRoots == /\ s.phase = "publish" /\ ~s.bytes
    /\ s' = [s EXCEPT !.phase = "leave", !.rootsPublished = TRUE,
        !.rootsComplete = RootsSupported /\ Fault # "OmitRoot",
        !.publishedRoots = IF ~RootsSupported THEN {} ELSE
            IF Fault = "OmitRoot" THEN RootClasses \ {"workspace"} ELSE RootClasses]
Leave == /\ s.phase = "leave" /\ ~s.bytes
    /\ s' = [s EXCEPT !.phase = "parked", !.guard = FALSE,
        !.exits = Append(@, [complete |-> RootClasses \subseteq s.publishedRoots,
            supported |-> RootsSupported, reason |-> Boundary,
            noCapability |-> ~s.cap.valid])]
EarlyDrop == /\ Fault = "EarlyDrop" /\ s.phase = "run" /\ s.cap.valid
    /\ s.guard /\ ~s.requested
    /\ s' = [s EXCEPT !.guard = FALSE]
Trace == /\ s.guard /\ ~s.traceWhileActive
    /\ s' = [s EXCEPT !.traceWhileActive = TRUE]
DifferentReceiver == /\ s.phase = "run" /\ ~s.requested /\ ~s.switchedRaw
    /\ s.cap.valid
    /\ s' = [s EXCEPT !.requestedRaw = 2, !.switchedRaw = TRUE]
Move == /\ ~s.moved /\ ~s.guard /\ ~s.bytes
    /\ (~s.otherGuard \/ Fault = "IgnoreOtherMutator")
    /\ ((s.rootsPublished /\ s.rootsComplete) \/ Fault = "EarlyDrop"
        \/ Fault = "EmptyHandoffMoves")
    /\ (~SnapshotActive \/ Fault = "BypassSnapshot")
    /\ s' = [s EXCEPT !.epoch = @ + 1, !.generation = @ + 1,
        !.rootGeneration = @ + 1, !.moved = TRUE,
        !.moveWithSnapshot = SnapshotActive, !.movedWithOther = s.otherGuard,
        !.movedWithoutRoots = ~s.rootsComplete]
OtherLeave == /\ s.otherGuard
    /\ s' = [s EXCEPT !.otherGuard = FALSE]
Rebind == /\ s.phase = "parked" /\ ~s.guard /\ ~s.bytes /\ ~s.rebound
    /\ s' = [s EXCEPT !.backend = @ + 1, !.rebound = TRUE]
ReuseOldSource == /\ s.moved /\ ~s.guard /\ ~s.reused
    /\ (~s.pin \/ Fault = "IgnoreEscapingPin")
    /\ s' = [s EXCEPT !.reused = TRUE]
ReleasePin == /\ s.pin /\ s.phase = "parked"
    /\ s' = [s EXCEPT !.pin = FALSE]
Remap == /\ ~s.remapped /\ (~s.bytes \/ Fault = "NoByteGuard")
    /\ s' = [s EXCEPT !.map = @ + 1, !.remapped = TRUE]
Next == Enter \/ Resolve \/ FormArgument \/ LockBytes \/ Copy \/ Unlock
    \/ Request \/ Invalidate \/ PublishRoots \/ Leave \/ EarlyDrop \/ Trace
    \/ Move \/ Rebind \/ ReuseOldSource \/ ReleasePin \/ Remap \/ DifferentReceiver
    \/ OtherLeave
    \/ RefuseIntent \/ ReconcileIntent
Spec == Init /\ [][Next]_vars

ReadsProtected == \A r \in {s.reads[i] : i \in 1..Len(s.reads)} : r.protected
ReadsMapped == \A r \in {s.reads[i] : i \in 1..Len(s.reads)} : r.mapped
ArgumentsFormedAfterPoll == \A r \in {s.reads[i] : i \in 1..Len(s.reads)} : r.freshArgument
BudgetBounded == s.units <= Budget
RootsPublishedCompletely == \A e \in {s.exits[i] : i \in 1..Len(s.exits)} :
    e.supported => e.complete
NoSnapshotBypass == ~s.moveWithSnapshot
OtherMutatorProtected == ~s.movedWithOther
IntentFreeAdmission == ~s.admittedWithIntent
MoveHasRootAuthority == ~s.movedWithoutRoots
EscapingPinProtected == ~(s.reused /\ s.pin)
NoReadWitness == Len(s.reads) = 0
NoReuseCapabilityWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].reusedCap
NoResumeAfterMoveWitness == ~\E i \in 1..Len(s.reads) :
    s.reads[i].serial = 2 /\ s.reads[i].epoch = 2
NoTraceWhileActiveWitness == ~s.traceWhileActive
NoHandoffWitness == Len(s.exits) = 0
NoPinnedMoveWitness == ~(s.moved /\ s.pin /\ ~s.reused)
NoWaitForOtherWitness == ~(s.phase = "parked" /\ s.otherGuard
    /\ s.rootsPublished /\ s.rootsComplete /\ ~s.moved)
NoIntentRejectWitness == ~s.entryRejected
NoEmptyResumeWitness == ~\E i \in 1..Len(s.reads) :
    s.reads[i].serial = 2 /\ s.reads[i].epoch = 1
=============================================================================
