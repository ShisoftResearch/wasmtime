---- MODULE RecoveredRoot ----
EXTENDS Naturals
CONSTANTS WantExtern, Object, Fault, Witness
VARIABLES phase, tag, referent, accepted, writes
vars == <<phase,tag,referent,accepted,writes>>
Init == /\ phase="decoded" /\ tag="unset" /\ referent=Object /\ accepted=FALSE /\ writes=0
Materialize == /\ phase="decoded" /\ phase'="ready"
 /\ tag'=(IF WantExtern /\ Fault#"wrongtype" THEN "extern" ELSE "any")
 /\ referent'=(IF Fault="lostinner" THEN 0 ELSE Object)
 /\ UNCHANGED <<accepted,writes>>
Install == /\ phase="ready" /\ phase'="done"
 /\ accepted'=(tag=(IF WantExtern THEN "extern" ELSE "any"))
 /\ UNCHANGED <<tag,referent,writes>>
Next == Materialize \/ Install
Spec == Init /\ [][Next]_vars
SupportedRecovery == phase="done" => accepted
ReferentPreserved == referent=Object
NoDurableWrites == writes=0
NotWitness == ~(Witness="complete" /\ phase="done" /\ accepted)
====
