---- MODULE CommitRetry ----
EXTENDS Naturals, Sequences
CONSTANTS Native, N, Fault, Witness, Start
VARIABLES phase, count, writes, lp, decision, effects, guard, retries, refused
vars == <<phase,count,writes,lp,decision,effects,guard,retries,refused>>
Init == /\ phase=(IF Start>0 THEN "retry" ELSE "publish") /\ count=Start /\ writes=Start /\ lp=0
        /\ decision="abortable" /\ effects=0 /\ guard=Native
        /\ retries=0 /\ refused=FALSE
Publish == /\ phase="publish" /\ count<N
           /\ count'=IF Native THEN N ELSE count+1
           /\ writes'=writes+(IF Native THEN N-count ELSE 1)
           /\ UNCHANGED <<phase,lp,decision,effects,guard,retries,refused>>
BatchComplete == /\ phase="publish" /\ count=N
 /\ phase'=(IF Fault="rejectcomplete" /\ retries>0 THEN "refused" ELSE "lp")
 /\ refused'=(Fault="rejectcomplete" /\ retries>0)
 /\ UNCHANGED <<count,writes,lp,decision,effects,guard,retries>>
Decide == /\ phase="lp" /\ phase'="complete"
 /\ lp'=lp+(IF N>0 THEN 1 ELSE 0) /\ decision'="force"
 /\ UNCHANGED <<count,writes,effects,guard,retries,refused>>
Finish == /\ phase="complete" /\ phase'="done" /\ effects'=1 /\ guard'=FALSE
 /\ UNCHANGED <<count,writes,lp,decision,retries,refused>>
Fail == /\ phase \in {"publish","lp","complete"} /\ retries=0
 /\ phase'="retry" /\ retries'=1
 /\ guard'=(IF Fault="dropguard" THEN FALSE ELSE guard)
 /\ UNCHANGED <<count,writes,lp,decision,effects,refused>>
Retry == /\ phase="retry"
 /\ phase'=(IF decision="force" /\ Fault#"repeatlp" THEN "complete"
            ELSE IF Native /\ count>0 /\ count<N THEN "refused" ELSE "publish")
 /\ UNCHANGED <<count,writes,lp,decision,effects,guard,retries,refused>>
Duplicate == /\ Fault="duplicate" /\ phase="retry" /\ count=N /\ N>0
 /\ writes'=writes+N /\ phase'="publish"
 /\ UNCHANGED <<count,lp,decision,effects,guard,retries,refused>>
Next == Publish \/ BatchComplete \/ Decide \/ Finish \/ Fail \/ Retry \/ Duplicate
Spec == Init /\ [][Next]_vars
NoDuplicate == writes=count /\ lp<=1
GuardHeld == Native /\ phase#"done" => guard
CompleteAccepted == ~(refused /\ count=N)
ReadyToFinish == phase="done" => decision="force" /\ count=N /\ effects=1
NativePartial == Native /\ Start>0 /\ Start<N => count=Start /\ lp=0 /\ effects=0
NotWitness == ~((Witness="retrydone" /\ phase="done" /\ retries=1) \/ (Witness="partialrefused" /\ phase="refused"))
====
