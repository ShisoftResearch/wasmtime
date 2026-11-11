------------------------ MODULE FreshInventory ------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Mode, Purpose, Fault, Goal
VARIABLE s
vars == <<s>>
A == <<0,7>>
B == <<1,7>>
Born == <<1,9>>
Empty == <<0,8>>
Discharged == <<1,10>>
Streams == {A,B,Born,Empty,Discharged}
Record(id,version,stream,lp,origin,carried) ==
    [id |-> id, version |-> version, stream |-> stream, lp |-> lp,
     origin |-> origin, carried |-> carried]
Ordinary == {Record(1,1,A,1,1,FALSE), Record(1,2,A,5,2,FALSE),
             Record(2,1,B,7,3,FALSE), Record(3,1,Born,2,4,FALSE)}
Carried == IF Mode="Selected" THEN {Record(4,1,Discharged,0,5,TRUE)} ELSE {}
Pending == Record(5,1,A,8,6,FALSE)
Candidates == Ordinary \cup Carried \cup
              (IF Fault="AdmitPending" THEN {Pending} ELSE {})
(* Endpoints are exclusive after the last committed final LP. This imports
   the cursor/identity lemma checked in same-call-suffix; positions here are
   ordered coordinates within an exact region+stream, not physical offsets. *)
FreshEnd(k) == IF k=A THEN 6 ELSE IF k=B THEN 8 ELSE IF k=Born THEN 3 ELSE 0
SavedEnd(k) == IF k=A THEN 2 ELSE 0
Endpoint(k) == IF Purpose="Saved" THEN SavedEnd(k)
               ELSE IF Fault="FirstCommit" /\ k=A THEN 2
               ELSE IF Fault="CollapseRegion" /\ k=B THEN FreshEnd(A)
               ELSE FreshEnd(k)
Covered(c) == c.carried \/ c.lp<Endpoint(c.stream)
Canonical(cs) == {<<c.id,c.version,c.origin>> :
     c \in {x \in cs : ~\E y \in cs : y.id=x.id /\ y.version>x.version}}
Historical == Canonical({c \in Candidates : Covered(c)})
Current == Canonical(Candidates)
Init == s=[ready |-> FALSE, result |-> {}]
Build == /\ ~s.ready
         /\ s'=[ready |-> TRUE,
                result |-> IF Purpose="Fresh" \/ Fault="CurrentForSaved"
                           THEN Current ELSE Historical]
Spec == Init /\ [][Build]_vars
FactoryEquivalent == s.ready /\ Purpose="Fresh" => s.result=Historical
SavedBoundaryRespected == s.ready /\ Purpose="Saved" => s.result=Historical
AllFreshCandidatesCovered == Purpose="Fresh" => \A c \in Candidates : Covered(c)
Witness == CASE Goal="Carried" -> s.ready /\ <<4,1,5>> \in s.result
             [] Goal="LatestAndBorn" -> s.ready /\ {<<1,2,2>>,<<3,1,4>>} \subseteq s.result
             [] Goal="SavedDiffers" -> s.ready /\ s.result#Current /\ Purpose="Saved"
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
