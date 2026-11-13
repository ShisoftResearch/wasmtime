----------------------------- MODULE Authority -----------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANTS Fault, MVCC
MaxEpoch == 6
Odd(e) == IF e = 0 THEN 0 ELSE IF e >= MaxEpoch
          THEN IF Fault = "WrapEpoch" THEN 1 ELSE 0 ELSE e + 1
Even(e) == IF e = 0 THEN 0 ELSE e + 1
Good(e) == e # 0 /\ e % 2 = 0
VARIABLE s
vars == <<s>>
Init == s = [epoch |-> 2, owner |-> "none", kind |-> "none", changes |-> 0,
    version |-> 1, decision |-> "pending", decisionTimestamp |-> 2,
    writerStep |-> "idle", phase |-> "ready", reads |-> <<>>, count |-> 0,
    witness |-> 2, body |-> 1, pre |-> 0, allowed |-> FALSE,
    cold |-> "idle", coldVersion |-> 0, coldBody |-> 0, future |-> 0,
    zeroSeen |-> FALSE, unrelated |-> FALSE, rejectedUnrelated |-> FALSE]
VisibleBody == IF s.decision = "committed" /\ (~MVCC \/ s.decisionTimestamp <= 1)
               THEN 2 ELSE 1
NoSemanticWriter == ~(s.owner = "other" /\ s.kind = "write")
BeginOther(k) == /\ s.owner = "none" /\ s.changes < 3
    /\ s' = [s EXCEPT !.owner = "other", !.kind = k,
        !.epoch = IF Fault = "NoOdd" THEN s.epoch ELSE Odd(s.epoch),
        !.changes = @ + 1, !.writerStep = "locked"]
UpdateOther == /\ s.owner = "other" /\ s.writerStep = "locked"
    /\ s' = [s EXCEPT !.version = IF s.kind = "write" THEN 2 ELSE @,
        !.writerStep = "updated", !.unrelated = @ \/ s.kind = "unrelated"]
DecideOther == /\ s.owner = "other" /\ s.writerStep = "updated"
    /\ s' = [s EXCEPT !.decision = IF s.kind = "write" THEN "committed" ELSE @,
        !.decisionTimestamp = IF Fault = "BackdatedCommit" THEN 1 ELSE @,
        !.writerStep = "decided"]
EndOther == /\ s.owner = "other"
    /\ (s.writerStep = "decided" \/ Fault = "ReleasePending")
    /\ s' = [s EXCEPT !.epoch = IF Fault = "NoOdd" THEN
        IF s.epoch = 0 \/ s.epoch >= MaxEpoch THEN 0 ELSE s.epoch + 2
        ELSE Even(s.epoch), !.owner = "none", !.writerStep = "idle",
        !.zeroSeen = @ \/ s.epoch = 0]
LateDecision == /\ Fault = "ReleasePending" /\ s.owner = "none"
    /\ s.version = 2 /\ s.decision = "pending"
    /\ s' = [s EXCEPT !.decision = "committed"]
ColdSelect == /\ s.cold = "idle" /\ s.phase = "ready" /\ NoSemanticWriter
    /\ s' = [s EXCEPT !.cold = "selected", !.coldVersion = s.version,
        !.coldBody = VisibleBody]
ColdLock == /\ s.cold = "selected" /\ s.owner = "none"
    /\ s' = [s EXCEPT !.owner = "cold", !.epoch = Odd(s.epoch), !.cold = "locked"]
ColdValidate == /\ s.cold = "locked" /\ s.owner = "cold"
    /\ (MVCC \/ s.coldVersion = s.version)
    /\ s' = [s EXCEPT !.future = Even(s.epoch), !.cold = "validated"]
ColdReject == /\ s.cold = "locked" /\ ~MVCC /\ s.coldVersion # s.version
    /\ s' = [s EXCEPT !.epoch = Even(s.epoch), !.owner = "none", !.cold = "done",
        !.zeroSeen = @ \/ s.epoch = 0]
ColdUnlock == /\ s.cold = "validated"
    /\ s' = [s EXCEPT !.epoch = Even(s.epoch), !.owner = "none", !.cold = "released",
        !.zeroSeen = @ \/ s.epoch = 0]
CaptureWitness == /\ s.cold = "released"
    /\ s' = [s EXCEPT !.witness = IF Fault = "LateWitness" THEN s.epoch ELSE s.future,
        !.body = s.coldBody, !.cold = "done"]
PreRead == /\ s.phase = "ready" /\ s.count < 2
    /\ s' = [s EXCEPT !.phase = "decoded", !.pre = s.epoch,
        !.allowed = MVCC \/ (Good(s.epoch) /\ s.epoch = s.witness)]
PostRead == /\ s.phase = "decoded"
    /\ LET accepted == s.allowed /\ (MVCC \/
                   (Good(s.epoch) /\ s.pre = s.epoch /\ s.epoch = s.witness))
       IN s' = [s EXCEPT !.phase = "ready", !.count = @ + 1,
           !.reads = Append(@,[accepted |-> accepted,
               valid |-> ~accepted \/ (s.body = VisibleBody /\ (MVCC \/ NoSemanticWriter)),
               mvcc |-> MVCC, body |-> s.body]),
           !.rejectedUnrelated = @ \/ (~accepted /\ s.unrelated)]
Next == (\E k \in {"write","unrelated"} : BeginOther(k)) \/ UpdateOther
    \/ DecideOther \/ EndOther \/ LateDecision \/ ColdSelect \/ ColdLock
    \/ ColdValidate \/ ColdReject \/ ColdUnlock \/ CaptureWitness \/ PreRead \/ PostRead
Spec == Init /\ [][Next]_vars
ReadsMatchPolicy == \A i \in 1..Len(s.reads) : s.reads[i].valid
ZeroSticky == s.zeroSeen => s.epoch = 0
NoAcceptedWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].accepted
NoFactoryWitness == s.cold # "done"
NoUnrelatedRejectWitness == ~s.rejectedUnrelated
NoOverflowWitness == ~s.zeroSeen
NoSnapshotPendingWitness == ~(MVCC /\ s.decision = "committed" /\
    \E i \in 1..Len(s.reads) : s.reads[i].accepted /\ s.reads[i].body = 1)
=============================================================================
