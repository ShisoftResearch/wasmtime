---- MODULE ExternOwner ----
EXTENDS Naturals
CONSTANTS Fault, Witness
VARIABLES consumer, resolved, rejected, effects
vars == <<consumer,resolved,rejected,effects>>
Init == /\ consumer=1 /\ resolved=0 /\ rejected=FALSE /\ effects=0
Switch == /\ consumer'=3-consumer /\ UNCHANGED <<resolved,rejected,effects>>
Read == /\ resolved'=(IF consumer=1 \/ Fault="skipowner" THEN consumer ELSE 0)
 /\ rejected'=(consumer#1 /\ Fault#"skipowner")
 /\ effects'=(IF consumer=1 THEN 1 ELSE IF Fault="skipowner" THEN 2 ELSE 0)
 /\ UNCHANGED consumer
Next == Switch \/ Read
Spec == Init /\ [][Next]_vars
NoForeignAlias == resolved#2 /\ effects#2
RefusalNoEffects == rejected => resolved=0 /\ effects=0
NotWitness == ~((Witness="foreign" /\ rejected) \/ (Witness="local" /\ resolved=1))
====
