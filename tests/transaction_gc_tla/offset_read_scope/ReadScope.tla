----------------------------- MODULE ReadScope -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, MaxScopes, Scenario, RequestEnd, ValidImage
EmptyProof == [raw |-> 0, generation |-> 0, epoch |-> 0, owner |-> 0,
                backend |-> 0, metadata |-> 0, extent |-> 0]
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "idle", scopes |-> 0, user |-> FALSE, lease |-> FALSE,
    bytes |-> FALSE, raw |-> 1, generation |-> 1, epoch |-> 1, owner |-> 1,
    backend |-> 1, metadata |-> 1, map |-> 1, limit |-> 16,
    forward |-> 0, outcome |-> "pending", grown |-> FALSE, moved |-> FALSE,
    changedBackend |-> FALSE, reused |-> FALSE, appended |-> FALSE,
    remapped |-> FALSE, committed |-> FALSE, rejected |-> FALSE,
    proof |-> EmptyProof, cached |-> EmptyProof, requestedRaw |-> 0,
    requestedBackend |-> 0, descriptorBackend |-> 0, savedForward |-> 0,
    savedOutcome |-> "pending", usedMap |-> 0, capturedMap |-> 0,
    samples |-> <<>>, reads |-> <<>>, sawGrowth |-> FALSE]

Active == s.phase \in {"enter","pin","auth","forward","outcome","lock","copy","unlock"}
ProofMatches == s.proof.raw = s.raw /\ s.proof.raw = s.requestedRaw
    /\ s.proof.generation = s.generation /\ s.proof.epoch = s.epoch
    /\ s.proof.owner = s.owner /\ s.proof.backend = s.backend
    /\ s.proof.backend = s.requestedBackend /\ s.proof.metadata = s.metadata
    /\ s.proof.extent = 16
Begin == /\ s.phase \in {"idle","done"} /\ s.scopes < MaxScopes
    /\ s' = [s EXCEPT !.phase = "enter", !.scopes = @ + 1, !.user = TRUE,
        !.requestedRaw = s.raw, !.requestedBackend = s.backend,
        !.descriptorBackend = IF Fault = "OldDescriptor" /\ s.descriptorBackend # 0
                              THEN s.descriptorBackend ELSE s.backend,
        !.proof = IF Fault = "CrossScope" THEN s.cached ELSE EmptyProof]
Pin == /\ s.phase = "enter" /\ s.user
    /\ s' = [s EXCEPT !.phase = "auth", !.lease = TRUE]
Authenticate == /\ s.phase = "auth" /\ s.user /\ s.lease
    /\ (ValidImage \/ Fault = "Unvalidated")
    /\ (s.descriptorBackend = s.backend \/ Fault = "OldDescriptor")
    /\ LET p == IF Fault = "CrossScope" /\ s.proof.raw # 0 THEN s.proof ELSE
            [raw |-> s.requestedRaw, generation |-> s.generation,
             epoch |-> s.epoch, owner |-> s.owner,
             backend |-> s.descriptorBackend, metadata |-> s.metadata, extent |-> 16]
       IN s' = [s EXCEPT !.phase = "forward", !.proof = p, !.cached = p,
         !.savedForward = s.forward, !.savedOutcome = s.outcome, !.capturedMap = s.map]
Reject == /\ s.phase = "auth" /\ ~ValidImage /\ Fault # "Unvalidated"
    /\ s' = [s EXCEPT !.phase = "done", !.user = FALSE, !.lease = FALSE, !.rejected = TRUE]
SampleForward == /\ s.phase = "forward"
    /\ LET seen == IF Fault = "CacheForward" THEN s.savedForward ELSE s.forward IN
       s' = [s EXCEPT !.phase = "outcome", !.samples = Append(@,
           [kind |-> "forward", observed |-> seen, actual |-> s.forward])]
SampleOutcome == /\ s.phase = "outcome"
    /\ LET seen == IF Fault = "CacheOutcome" THEN s.savedOutcome ELSE s.outcome IN
       s' = [s EXCEPT !.phase = "lock", !.samples = Append(@,
           [kind |-> "outcome", observed |-> seen, actual |-> s.outcome])]
LockBytes == /\ s.phase = "lock"
    /\ s' = [s EXCEPT !.phase = "copy", !.bytes = TRUE,
        !.usedMap = IF Fault = "CachePointer" THEN s.capturedMap ELSE s.map]
Copy == /\ s.phase = "copy"
    /\ (s.user \/ Fault = "DropUser") /\ (s.lease \/ Fault = "DropLease")
    /\ IF RequestEnd <= (IF Fault = "ChunkBounds" THEN s.limit ELSE s.proof.extent)
       THEN s' = [s EXCEPT !.phase = "unlock", !.reads = Append(@,
         [authorized |-> s.user /\ s.lease /\ ProofMatches /\ ValidImage,
          mapping |-> s.usedMap = s.map /\ s.bytes,
          inObject |-> RequestEnd <= 16, remapped |-> s.remapped,
          grew |-> s.grown, committed |-> s.committed, appended |-> s.appended,
          epoch |-> s.epoch, scope |-> s.scopes])]
       ELSE s' = [s EXCEPT !.phase = "unlock", !.rejected = TRUE]
Unlock == /\ s.phase = "unlock"
    /\ s' = [s EXCEPT !.phase = "done", !.bytes = FALSE, !.lease = FALSE, !.user = FALSE]
PublishAppend == /\ ~s.appended /\ Scenario \in {"publication","all"}
    /\ s' = [s EXCEPT !.forward = 2, !.appended = TRUE]
Commit == /\ ~s.committed /\ Scenario \in {"publication","all"}
    /\ s' = [s EXCEPT !.outcome = "committed", !.committed = TRUE]
Remap == /\ ~s.remapped /\ Scenario \in {"remap","all"}
    /\ (~s.bytes \/ Fault = "NoByteLock")
    /\ s' = [s EXCEPT !.map = @ + 1, !.remapped = TRUE]
Grow == /\ ~s.grown /\ Scenario \in {"remap","all"} /\ ~s.bytes
    /\ s' = [s EXCEPT !.limit = 32, !.grown = TRUE]
GC == /\ Scenario \in {"reentry","all"} /\ ~s.moved /\ ~s.user /\ ~s.lease /\ ~s.bytes
    /\ s' = [s EXCEPT !.raw = 2, !.epoch = @ + 1, !.metadata = 2, !.moved = TRUE]
ReplaceBackend == /\ Scenario = "descriptor" /\ ~s.changedBackend
    /\ ~s.user /\ ~s.lease /\ ~s.bytes
    /\ s' = [s EXCEPT !.backend = 2, !.owner = 2, !.raw = 2,
        !.generation = 2, !.epoch = @ + 1, !.metadata = 2, !.changedBackend = TRUE]
EarlyUserDrop == /\ Fault = "DropUser" /\ s.phase = "copy" /\ s.user
    /\ s' = [s EXCEPT !.user = FALSE]
EarlyLeaseDrop == /\ Fault = "DropLease" /\ s.phase = "copy" /\ s.lease
    /\ s' = [s EXCEPT !.lease = FALSE]
Next == Begin \/ Pin \/ Authenticate \/ Reject \/ SampleForward \/ SampleOutcome
    \/ LockBytes \/ Copy \/ Unlock \/ PublishAppend \/ Commit \/ Remap \/ Grow
    \/ GC \/ ReplaceBackend \/ EarlyUserDrop \/ EarlyLeaseDrop
Spec == Init /\ [][Next]_vars

ReadsAuthorized == \A i \in 1..Len(s.reads) : s.reads[i].authorized
ReadsMapped == \A i \in 1..Len(s.reads) : s.reads[i].mapping
ObjectBounds == \A i \in 1..Len(s.reads) : s.reads[i].inObject
MutableFresh == \A i \in 1..Len(s.samples) : s.samples[i].observed = s.samples[i].actual
ByteGuard == s.bytes => s.phase \in {"copy","unlock"}
NoReadWitness == Len(s.reads) = 0
NoRemapReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].remapped
NoGrowingReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].grew
NoCommitReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].committed
NoAppendReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].appended
NoNewEpochReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].scope = 2 /\ s.reads[i].epoch > 1
NoRejectWitness == ~s.rejected
=============================================================================
