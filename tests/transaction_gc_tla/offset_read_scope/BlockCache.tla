----------------------------- MODULE BlockCache -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, BadBlock
Blocks == 1..3
Requests == <<{1},{1,2},{2,3},{1}>>
VARIABLE s
vars == <<s>>
Init == s = [request |-> 1, phase |-> "start", cache |-> <<>>,
    checked |-> {}, loads |-> [b \in Blocks |-> 0], reads |-> <<>>,
    rejected |-> FALSE, evicted |-> {}, misses |-> <<>>]
Cached == {s.cache[i] : i \in 1..Len(s.cache)}
Required == Requests[s.request]
Start == /\ s.phase = "start" /\ s.request <= Len(Requests)
    /\ s' = [s EXCEPT !.phase = IF Fault="OneCertifiesAll" /\ Len(s.cache)>0
          THEN "copy" ELSE "validate", !.checked = Required \cap Cached]
Hit(b) == /\ s.phase="validate" /\ b \in Required \ s.checked /\ b \in Cached
    /\ s' = [s EXCEPT !.checked = @ \cup {b}]
Load(b) == /\ s.phase="validate" /\ b \in Required \ s.checked /\ b \notin Cached
    /\ b # BadBlock
    /\ s' = [s EXCEPT !.checked = @ \cup {b}, !.loads[b] = @+1,
       !.cache = IF Len(s.cache)=2 THEN Append(Tail(s.cache),b) ELSE Append(s.cache,b),
       !.evicted = IF Len(s.cache)=2 THEN @ \cup {s.cache[1]} ELSE @,
       !.misses = Append(@,[block |-> b, loaded |-> TRUE])]
Reject(b) == /\ s.phase="validate" /\ b \in Required \ s.checked /\ b=BadBlock
    /\ s' = [s EXCEPT !.phase="done", !.rejected=TRUE]
Ready == /\ s.phase="validate" /\ Required \subseteq s.checked
    /\ s' = [s EXCEPT !.phase="copy"]
Copy == /\ s.phase="copy"
    /\ s' = [s EXCEPT !.reads=Append(@,[covered |-> Required \subseteq s.checked,
          valid |-> BadBlock \notin Required]), !.request=@+1,
          !.phase=IF s.request=Len(Requests) THEN "done" ELSE "start"]
Next == Start \/ (\E b \in Blocks : Hit(b) \/ Load(b) \/ Reject(b)) \/ Ready \/ Copy
Spec == Init /\ [][Next]_vars
EveryRequestCovered == \A i \in 1..Len(s.reads) : s.reads[i].covered
EveryCopyValid == \A i \in 1..Len(s.reads) : s.reads[i].valid
CacheBounded == Len(s.cache)<=2 /\ Cardinality(Cached)=Len(s.cache)
NoWidenedRequestWitness == Len(s.reads)<2
NoEvictRevisitWitness == ~(s.phase="done" /\ ~s.rejected /\ 1 \in s.evicted /\ s.loads[1]>=2)
NoBadMemberRejectWitness == ~s.rejected
=============================================================================
