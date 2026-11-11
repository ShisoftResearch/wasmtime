---- MODULE ExternHistory ----
EXTENDS Naturals
CONSTANTS Fault, Witness
VARIABLES versions, head, bridges, snapshot, snapHead, replaced, pruned
vars == <<versions,head,bridges,snapshot,snapHead,replaced,pruned>>
Init == /\ versions={1} /\ head=1 /\ bridges={1} /\ snapshot=FALSE /\ snapHead=0 /\ replaced=FALSE /\ pruned=FALSE
Begin == /\ ~snapshot /\ snapshot'=TRUE /\ snapHead'=head /\ pruned'=FALSE
 /\ UNCHANGED <<versions,head,bridges,replaced>>
End == /\ snapshot /\ snapshot'=FALSE /\ snapHead'=0
 /\ UNCHANGED <<versions,head,bridges,replaced,pruned>>
Replace == /\ ~replaced /\ head=1 /\ replaced'=TRUE /\ head'=2 /\ versions'=versions\cup{2} /\ bridges'=bridges\cup{2} /\ pruned'=FALSE
 /\ UNCHANGED <<snapshot,snapHead>>
Clear == /\ head#0 /\ head'=0 /\ pruned'=FALSE /\ UNCHANGED <<versions,bridges,snapshot,snapHead,replaced>>
PruneVersions == /\ ~snapshot /\ versions'=({head}\ {0}) /\ UNCHANGED <<head,bridges,snapshot,snapHead,replaced,pruned>>
PruneBridges == /\ ~snapshot
 /\ bridges'=(IF Fault="omithead" THEN {} ELSE bridges\cap (IF Fault="keepold" THEN versions ELSE ({head}\ {0})))
 /\ pruned'=TRUE /\ UNCHANGED <<versions,head,snapshot,snapHead,replaced>>
Next == Begin \/ End \/ Replace \/ Clear \/ PruneVersions \/ PruneBridges
Spec == Init /\ [][Next]_vars
SnapshotRooted == snapshot /\ snapHead#0 => snapHead\in bridges
HeadRooted == head#0 => head\in bridges
EmptyPruneReclaims == pruned /\ ~snapshot /\ head=0 => bridges={}
NotWitness == ~((Witness="head" /\ pruned /\ head=1 /\ 1\in bridges) \/
 (Witness="released" /\ head=0 /\ versions#{} /\ bridges={} /\ replaced) \/
 (Witness="oldreader" /\ snapshot /\ snapHead=1 /\ head=2 /\ 1\in bridges))
====
