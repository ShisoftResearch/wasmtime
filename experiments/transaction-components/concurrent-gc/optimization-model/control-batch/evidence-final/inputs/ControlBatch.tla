---------------------------- MODULE ControlBatch ----------------------------
EXTENDS Integers, Sequences, FiniteSets, TLC
CONSTANTS Fault, Budget, Limit, Mode, Errors
(* Units abstract bytes: minimum 2 represents native minimum 56.
   Each bulk transition returns at most 2, representing bounded step output. *)
MinBudget == 2
R(p,q,b,c,cb,r,m,k) ==
    [phase |-> p, next |-> q, bytes |-> b, copied |-> c,
     copiedBytes |-> cb, reused |-> r, metadata |-> m, kind |-> k]
CopyTape == <<
 R("Select","Validate",0,0,0,0,1,"plain"),
 R("Validate","Validate",2,0,0,0,0,"plain"),
 R("Validate","Validate",0,0,0,0,0,"plain"),
 R("Validate","Allocate",2,0,0,0,0,"plain"),
 R("Allocate","Copy",0,0,0,0,0,"fence"),
 R("Copy","Copy",2,0,0,0,0,"fence"),
 R("Copy","Verify",1,0,0,0,0,"fence"),
 R("Verify","Verify",2,0,0,0,0,"plain"),
 R("Verify","Finish",1,0,0,0,0,"plain"),
 R("Finish","Publish",0,0,0,0,0,"fence"),
 R("Publish","Select",0,0,0,0,0,"plain"),
 R("Select","Check",0,0,0,0,0,"plain"),
 R("Check","Check",0,2,3,0,0,"publication"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Ready",0,0,0,0,0,"plain") >>
ReuseTape == <<
 R("Select","Validate",0,0,0,0,1,"plain"),
 R("Validate","Validate",2,0,0,0,0,"plain"),
 R("Validate","Reuse",1,0,0,0,0,"plain"),
 R("Reuse","Select",0,0,0,1,1,"plain"),
 R("Select","Check",0,0,0,0,0,"plain"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Ready",0,0,0,0,0,"plain") >>
InPlaceTape == <<
 R("Select","Validate",0,0,0,0,1,"plain"),
 R("Validate","Validate",2,0,0,0,0,"plain"),
 R("Validate","Allocate",1,0,0,0,0,"plain"),
 R("Allocate","Select",0,0,0,0,1,"plain"),
 R("Select","Check",0,0,0,0,0,"plain"),
 R("Check","Check",0,0,0,0,1,"plain"),
 R("Check","Ready",0,0,0,0,0,"plain") >>
Tape == CASE Mode="Copy" -> CopyTape
          [] Mode="Reuse" -> ReuseTape
          [] Mode="InPlace" -> InPlaceTape
N == Len(Tape)
Fields == {"bytes", "copied", "copiedBytes", "reused", "metadata"}
Zero == [f \in Fields |-> 0]
Plus(a,b) == [f \in Fields |-> a[f]+b[f]]
RECURSIVE Sum(_)
Sum(s) == IF Len(s)=0 THEN Zero ELSE Plus(Sum(SubSeq(s,1,Len(s)-1)),Tape[s[Len(s)]])
Repeatable(p) == p \in {"Validate","Verify","Check"}
VARIABLES pc, ack, durable, installed, totals, batch, used, startPhase,
          slices, completed, raw,
          status, needStop, closed, attempts, event, failureAt, batchWitness,
          byteWitness, countWitness, phaseWitness, pubWitness, hiddenWitness,
          errorPrefixWitness, ackLossWitness
vars == <<pc, ack, durable, installed, totals, batch, used, startPhase,
          slices, completed, raw,
          status, needStop, closed, attempts, event, failureAt, batchWitness,
          byteWitness, countWitness, phaseWitness, pubWitness, hiddenWitness,
          errorPrefixWitness, ackLossWitness>>
Init == /\ pc=1 /\ ack= << >> /\ durable={} /\ installed=0 /\ totals=Zero
        /\ slices=0 /\ completed= << >> /\ raw={}
        /\ batch= << >> /\ used=0 /\ startPhase="Select" /\ status="Running"
        /\ needStop=FALSE /\ closed=TRUE /\ attempts=0 /\ event="Init"
        /\ failureAt=0 /\ batchWitness=FALSE /\ byteWitness=FALSE
        /\ countWitness=FALSE /\ phaseWitness=FALSE /\ pubWitness=FALSE
        /\ hiddenWitness=FALSE /\ errorPrefixWitness=FALSE /\ ackLossWitness=FALSE
CanStep == /\ (status="Running" \/ (Fault="Retry" /\ status="Failed")) /\ pc<=N
           /\ (Fault="Continue" \/ ~needStop)
           /\ (Fault="Count" \/ Len(batch)<Limit)
           /\ (Fault="Bytes" \/ Budget-used>=MinBudget)
           /\ (Len(batch)=0 \/ Fault="Phase" \/ Tape[pc].phase=startPhase)
           /\ (Len(batch)=0 \/ Fault="CopiedOnly" \/ Tape[pc].kind="plain")
Success ==
 /\ CanStep
 /\ LET t == Tape[pc]
        nextBatch == Append(batch,pc)
        stop == t.next # t.phase \/ ~Repeatable(t.phase) \/ t.kind # "plain" \/ t.next="Ready"
    IN /\ ack'=Append(ack,pc) /\ pc'=pc+1
       /\ totals'=IF Fault="Counter" THEN Plus(totals,[t EXCEPT !.metadata=0]) ELSE Plus(totals,t)
       /\ batch'=nextBatch /\ used'=used+t.bytes
       /\ startPhase'=IF Len(batch)=0 THEN t.phase ELSE startPhase
       /\ durable'=IF t.kind="publication" THEN durable \cup {pc} ELSE durable
       /\ installed'=IF t.kind="publication" THEN t.copied ELSE installed
       /\ needStop'=IF Fault="Phase" THEN (t.kind # "plain")
                    ELSE IF Fault="CopiedOnly" THEN (t.copied>0 \/ t.next # t.phase)
                    ELSE stop
       /\ batchWitness'=(batchWitness \/ Len(nextBatch)>1)
       /\ byteWitness'=(byteWitness \/ Budget-used'<MinBudget)
       /\ countWitness'=(countWitness \/ Len(nextBatch)=Limit)
       /\ phaseWitness'=(phaseWitness \/ t.next # t.phase)
       /\ pubWitness'=(pubWitness \/ t.kind="publication")
       /\ hiddenWitness'=(hiddenWitness \/ (t.kind="fence" /\ t.copied=0))
 /\ slices'=IF Fault="Slices" THEN slices+1 ELSE slices
 /\ raw'=IF Tape[pc].kind="fence" THEN raw \cup {pc} ELSE raw
 /\ attempts'=attempts+1 /\ event'="Success"
 /\ UNCHANGED <<status,closed,failureAt,errorPrefixWitness,ackLossWitness,completed>>

Fail ==
 /\ Errors /\ CanStep
 /\ \E outcome \in {"Before","Raw","Committed"}, prefix \in 0..2 :
    /\ (Fault="AckCounters" => outcome="Committed")
    /\ (outcome="Committed" => Tape[pc].kind="publication")
    /\ (outcome="Raw" => Tape[pc].kind="fence")
    /\ (outcome # "Committed" => prefix=0)
    /\ durable'=IF outcome="Committed" THEN durable \cup {pc} ELSE durable
    /\ installed'=IF outcome="Committed" THEN prefix ELSE installed
    /\ ackLossWitness'=(ackLossWitness \/ outcome="Committed")
    /\ raw'=IF outcome="Raw" THEN raw \cup {pc} ELSE raw
 /\ failureAt'=pc /\ status'="Failed" /\ event'="Error"
 /\ totals'=IF Fault="RollbackCounters" THEN Zero
             ELSE IF Fault="AckCounters" THEN Plus(totals,Tape[pc]) ELSE totals
 /\ closed'=IF Fault="Admission" THEN FALSE ELSE closed
 /\ attempts'=attempts+1
 /\ errorPrefixWitness'=(errorPrefixWitness \/ Len(batch)>0)
 /\ UNCHANGED <<pc,ack,batch,used,startPhase,needStop,batchWitness,
                byteWitness,countWitness,phaseWitness,pubWitness,hiddenWitness,slices,completed>>

EndBatch ==
 /\ status="Running" /\ Len(batch)>0
 /\ (needStop \/ Len(batch)>=Limit \/ Budget-used<MinBudget \/ pc>N)
 /\ status'=IF pc>N THEN "Ready" ELSE "Between"
 /\ event'="EndBatch" /\ slices'=slices+1 /\ completed'=Append(completed,batch)
 /\ UNCHANGED <<pc,ack,durable,installed,totals,batch,used,startPhase,needStop,
                closed,attempts,failureAt,batchWitness,byteWitness,countWitness,
                phaseWitness,pubWitness,hiddenWitness,errorPrefixWitness,ackLossWitness,raw>>
Resume ==
 /\ status="Between" /\ status'="Running" /\ batch'= << >> /\ used'=0
 /\ needStop'=FALSE /\ event'="Resume"
 /\ UNCHANGED <<pc,ack,durable,installed,totals,startPhase,closed,attempts,
                failureAt,batchWitness,byteWitness,countWitness,phaseWitness,
                pubWitness,hiddenWitness,errorPrefixWitness,ackLossWitness,slices,completed,raw>>
(* Failed preparation is terminal here: maintenance replay belongs to the
   existing protocol. No blind retry or synthetic acknowledgement is modeled. *)
Next == Success \/ Fail \/ EndBatch \/ Resume
Spec == Init /\ [][Next]_vars
Prefix == ack = SubSeq([i \in 1..N |-> i],1,pc-1)
Accounting == totals=Sum(ack) /\ used=Sum(batch).bytes
Bounds == Len(batch)<=Limit /\ used<=Budget
SamePhase == \A i \in 1..Len(batch) : Tape[batch[i]].phase=startPhase
Boundaries == \A i \in 1..Len(batch) :
    Tape[batch[i]].kind # "plain" => Len(batch)=1
NoCrossPhase == \A i \in 1..(Len(batch)-1) :
    Tape[batch[i]].phase=Tape[batch[i]].next /\ Repeatable(Tape[batch[i]].phase)
Admission == closed
DurablePrefix == /\ durable \subseteq {i \in 1..N : Tape[i].kind="publication"}
                 /\ \A i \in durable : i<pc \/ (status="Failed" /\ i=failureAt)
                 /\ installed<=2
FailureStops == status="Failed" => pc=failureAt
ReadyExact == status="Ready" => pc=N+1 /\ totals=Sum([i \in 1..N |-> i])
Slices == slices=Len(completed)
Attempts == attempts=Len(ack)+(IF status="Failed" THEN 1 ELSE 0)
RawPrefix == /\ raw \subseteq {i \in 1..N : Tape[i].kind="fence"}
             /\ \A i \in raw : i<pc \/ (status="Failed" /\ i=failureAt)
TypeOK == /\ pc \in 1..(N+1) /\ installed \in 0..2
          /\ status \in {"Running","Between","Failed","Ready"}
          /\ ack \in Seq(1..N) /\ batch \in Seq(1..N)
          /\ used \in Nat /\ slices \in Nat /\ attempts \in Nat
          /\ totals \in [Fields -> Nat]
NoPartialInstallWitness == ~(status="Failed" /\ installed=1 /\ durable # {})
NoRawErrorWitness == ~(status="Failed" /\ failureAt \in raw)
NoBatchWitness == ~batchWitness
NoByteWitness == ~byteWitness
NoCountWitness == ~countWitness
NoPhaseWitness == ~phaseWitness
NoPublicationWitness == ~pubWitness
NoHiddenWitness == ~hiddenWitness
NoErrorPrefixWitness == ~errorPrefixWitness
NoAckLossWitness == ~ackLossWitness
NoReadyWitness == status # "Ready"
=============================================================================
