---- MODULE StagedExtern ----
EXTENDS Naturals
CONSTANTS Externalized, Registered, Fault, Witness
VARIABLES phase, address, ownedAddress, rawSnapshot, bridge, innerAddress, innerSnapshot, goodRead, accepted, movedRead
vars == <<phase,address,ownedAddress,rawSnapshot,bridge,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
Init == /\ phase="empty" /\ address=1 /\ ownedAddress=1 /\ rawSnapshot=0 /\ bridge=FALSE
 /\ innerAddress=1 /\ innerSnapshot=1 /\ goodRead=TRUE /\ accepted=FALSE /\ movedRead=FALSE
Stage == /\ phase="empty" /\ phase'="active" /\ rawSnapshot'=address /\ bridge'=TRUE
 /\ UNCHANGED <<address,ownedAddress,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
Suspend == /\ phase="active" /\ phase'="suspended"
 /\ UNCHANGED <<address,ownedAddress,rawSnapshot,bridge,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
Prepare == /\ phase \in {"active","suspended"}
 /\ phase'=(IF Externalized \/ Registered \/ Fault="weakenidentity" THEN "terminal" ELSE "refused")
 /\ accepted'=(Externalized \/ Registered \/ Fault="weakenidentity")
 /\ UNCHANGED <<address,ownedAddress,rawSnapshot,bridge,innerAddress,innerSnapshot,goodRead,movedRead>>
Install == /\ phase="terminal" /\ phase'="installed"
 /\ UNCHANGED <<address,ownedAddress,rawSnapshot,bridge,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
NativeMove == /\ phase \in {"active","suspended","terminal","installed"} /\ address<3
 /\ address'=address+1 /\ ownedAddress'=(IF bridge THEN address+1 ELSE ownedAddress)
 /\ UNCHANGED <<phase,rawSnapshot,bridge,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
InnerMove == /\ Externalized /\ phase \in {"active","suspended","terminal"} /\ innerAddress=1
 /\ innerAddress'=2 /\ innerSnapshot'=(IF Fault="omitinner" THEN innerSnapshot ELSE 2)
 /\ UNCHANGED <<phase,address,ownedAddress,rawSnapshot,bridge,goodRead,accepted,movedRead>>
Prune == /\ phase="suspended" /\ Fault="omitvisitor" /\ bridge
 /\ bridge'=FALSE
 /\ UNCHANGED <<phase,address,ownedAddress,rawSnapshot,innerAddress,innerSnapshot,goodRead,accepted,movedRead>>
Read == /\ phase \in {"active","suspended","terminal","installed"}
 /\ goodRead'=(goodRead /\ bridge /\ (IF Fault="rawsnapshot" THEN rawSnapshot ELSE ownedAddress)=address
               /\ (~Externalized \/ innerSnapshot=innerAddress))
 /\ movedRead'=(movedRead \/ (address>1 /\ phase="installed"))
 /\ UNCHANGED <<phase,address,ownedAddress,rawSnapshot,bridge,innerAddress,innerSnapshot,accepted>>
Next == Stage \/ Suspend \/ Prepare \/ Install \/ NativeMove \/ InnerMove \/ Prune \/ Read
Spec == Init /\ [][Next]_vars
FreshReads == goodRead
RootsKept == phase \in {"active","suspended","terminal","installed"} => bridge
InnerKept == Externalized => innerSnapshot=innerAddress
IdentityGate == accepted => Externalized \/ Registered
NotWitness == ~((Witness="movedinstalled" /\ movedRead) \/ (Witness="refused" /\ phase="refused"))
====
