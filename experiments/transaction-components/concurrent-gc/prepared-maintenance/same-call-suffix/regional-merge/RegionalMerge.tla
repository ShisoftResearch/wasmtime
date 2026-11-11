----------------------- MODULE RegionalMerge -----------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Fault, Goal
VARIABLE s
vars == <<s>>
Regions == {0,1}
(* 0 is a present regional None; 1 and 2 are unequal complete observations.
   Equality abstracts ALL scope/baseline/stream-map fields. Absent map entries
   are represented separately by seen. Empty nonobject groups do not imply
   an absent observation. history is a specification oracle, not native data. *)
Values(h) == {h[i] : i \in 1..Len(h)}
Expected(h) == IF 0 \in Values(h) \/ Cardinality(Values(h))#1 THEN 0
               ELSE CHOOSE v \in Values(h) : TRUE
Init == s=[seen |-> {}, value |-> [r \in Regions |-> 0],
           history |-> [r \in Regions |-> <<>>], steps |-> 0,
           emptyGroups |-> FALSE]
Merge == /\ s.steps<4
         /\ \E r \in Regions, incoming \in {0,1,2}, empty \in BOOLEAN :
            LET old==s.value[r]
                merged==IF r \notin s.seen THEN incoming
                        ELSE IF Fault="Resurrect" /\ old=0 THEN incoming
                        ELSE IF Fault="LastWins" THEN incoming
                        ELSE IF old=incoming THEN old ELSE 0
                skip==Fault="SkipEmptyGroups" /\ empty
            IN s'=[s EXCEPT !.steps=@+1,
                 !.history[r]=Append(@,incoming),
                 !.seen=IF skip THEN @ ELSE @ \cup {r},
                 !.value[r]=IF skip THEN @ ELSE merged,
                 !.emptyGroups=@ \/ empty]
Spec == Init /\ [][Merge]_vars
ExactMerge == \A r \in Regions :
    /\ (r \in s.seen) = (Len(s.history[r])>0)
    /\ r \in s.seen => s.value[r]=Expected(s.history[r])
DisabledAbsorbing == \A r \in Regions :
    (0 \in Values(s.history[r]) \/ Cardinality(Values(s.history[r]))>1)
    => s.value[r]=0
Witness == CASE Goal="ConflictThenRepeat" ->
                  s.history[0] = <<1,2,1>> /\ s.value[0]=0
             [] Goal="NoneThenValid" ->
                  s.history[0] = <<0,1>> /\ s.value[0]=0
             [] Goal="EqualEmptyGroups" ->
                  s.history[0] = <<1,1>> /\ s.value[0]=1 /\ s.emptyGroups
             [] OTHER -> FALSE
NotWitness == ~Witness
=====================================================================
