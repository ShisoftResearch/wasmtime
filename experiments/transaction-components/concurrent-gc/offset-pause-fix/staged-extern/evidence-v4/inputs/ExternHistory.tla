---- MODULE ExternHistory ----
EXTENDS Naturals
CONSTANTS Fault, Witness
VARIABLES versions, head, bridges, snapshot, replaced, pruned
vars == <<versions,head,bridges,snapshot,replaced,pruned>>
Init == /\ versions={1} /\ head=1 /\ bridges={1} /\ snapshot=FALSE /\ replaced=FALSE /\ pruned=FALSE
Begin == /\ ~snapshot /\ snapshot'=TRUE /\ UNCHANGED <<versions,head,bridges,replaced,pruned>>
End == /\ snapshot /\ snapshot'=FALSE /\ UNCHANGED <<versions,head,bridges,replaced,pruned>>
Replace == /\ ~replaced /\ head=1 /\ replaced'=TRUE /\ head'=2 /\ versions'=versions\cup{2} /\ bridges'=bridges\cup{2}
 /\ UNCHANGED <<snapshot,pruned>>
Clear == /\ head#0 /\ head'=0 /\ UNCHANGED <<versions,bridges,snapshot,replaced,pruned>>
PruneVersions == /\ ~snapshot /\ versions'=({head}\ {0}) /\ UNCHANGED <<head,bridges,snapshot,replaced,pruned>>
PruneBridges == /\ ~snapshot /\ bridges'=(IF Fault="omithead" THEN {} ELSE bridges\cap versions) /\ pruned'=TRUE
 /\ UNCHANGED <<versions,head,snapshot,replaced>>
Next == Begin \/ End \/ Replace \/ Clear \/ PruneVersions \/ PruneBridges
Spec == Init /\ [][Next]_vars
RetainedRooted == versions\subseteq bridges
HeadRooted == head#0 => head\in bridges
NotWitness == ~((Witness="head" /\ pruned /\ head=1 /\ 1\in bridges) \/
 (Witness="released" /\ head=0 /\ versions={} /\ bridges={} /\ replaced))
====
