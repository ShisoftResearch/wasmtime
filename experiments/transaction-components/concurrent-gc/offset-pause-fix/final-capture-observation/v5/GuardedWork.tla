---------------- MODULE GuardedWork ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal, Regions, WrongReader, LeafError, TokenA, TokenB
VARIABLE s
vars == <<s>>
Kinds == {"owner", "session", "policy", "native", "pending", "registration", "preparing"}
Init == s = [phase |-> "Pre", invalid |-> {}, checked |-> {}, local |-> 0,
 changed |-> FALSE, rejected |-> FALSE, accepted |-> FALSE,
 post |-> FALSE, unsafe |-> FALSE, visits |-> 0, error |-> FALSE]
(* One guard boundary abstracts the existing per-participant locks. Native
 owner/policy mutations still require their real exclusion interlocks. This
 models invalidation between global/local checks, not arbitrary memory races
 inside a mutex, wall time, nor an atomic cohort lock implementation. *)
Good == s.invalid = {}
Binding == ~WrongReader \/ Fault="SkipReader"
Tokens == (TokenA="Current" /\ TokenB="Current") \/ Fault="SkipToken"
Pre == /\ s.phase="Pre"
 /\ IF Good /\ Tokens THEN s'=[s EXCEPT !.phase="Local", !.checked=Kinds,
       !.visits=@+Regions] ELSE s'=[s EXCEPT !.phase="Done", !.rejected=TRUE]
Local == /\ s.phase="Local" /\ s.local<Regions
 /\ IF Binding THEN s'=[s EXCEPT !.local=@+1]
     ELSE s'=[s EXCEPT !.phase="Done", !.rejected=TRUE]
Body == /\ s.phase="Local" /\ s.local=Regions
 /\ s'=[s EXCEPT !.phase=IF LeafError /\ Fault="SkipErrorPost" THEN "Return" ELSE "Post",
     !.error=LeafError]
Post == /\ s.phase="Post"
 /\ IF Good \/ Fault="SkipPost" THEN
     s'=[s EXCEPT !.phase="Return", !.post=TRUE,
         !.unsafe=@ \/ ~Good,
         !.visits=@+IF Fault="Quadratic" THEN Regions*Regions ELSE Regions]
     ELSE s'=[s EXCEPT !.phase="Done", !.rejected=TRUE, !.post=TRUE]
Return == /\ s.phase="Return"
 /\ s'=[s EXCEPT !.phase="Done", !.accepted=~s.error,
     !.unsafe=@ \/ WrongReader \/ ~s.post \/ TokenA#"Current" \/ TokenB#"Current"]
Change == /\ s.phase \in {"Local","Post"} /\ ~s.changed
 /\ \E k \in Kinds: s'=[s EXCEPT !.invalid={k}, !.changed=TRUE]
Next == Pre \/ Local \/ Body \/ Post \/ Return \/ Change
Spec == Init /\ [][Next]_vars
SafeReturn == ~s.unsafe
LinearGuard == s.visits<=2*Regions
Witness == CASE Goal="Success" -> s.accepted /\ ~s.changed
 [] Goal="ErrorPost" -> s.phase="Done" /\ s.error /\ s.post /\ ~s.changed
 [] Goal="RejectChange" -> s.changed /\ s.rejected /\ s.post
 [] Goal="RejectReader" -> WrongReader /\ s.rejected
 [] OTHER -> FALSE
NotWitness == ~Witness
=====================================================
