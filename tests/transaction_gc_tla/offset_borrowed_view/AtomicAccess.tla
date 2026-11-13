----------------------------- MODULE AtomicAccess -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, AuxBase, Format, Writable
Cell == IF Fault="MisalignedCell" THEN AuxBase+64
        ELSE ((AuxBase+64+7)\div8)*8
TailBytes == IF Fault="OldTailSize" THEN 72 ELSE 80
VARIABLE s
vars == <<s>>
Init == s=[users |-> 1, hostPin |-> TRUE, generation |-> 1, observed |-> 1,
    atomicLoads |-> 0, atomicWriters |-> 0, broadRead |-> FALSE,
    broadWrite |-> FALSE, reused |-> FALSE, remapped |-> FALSE,
    aliasAlive |-> TRUE, rejected |-> FALSE, accessed |-> FALSE,
    layoutOK |-> TRUE, writableOK |-> TRUE]
Usable == Format=2 /\ TailBytes=80 /\ Cell%8=0 /\ Cell+8<=AuxBase+TailBytes /\ Writable
BeginLoad == /\ s.atomicLoads=0 /\ s.users>0 /\ s.aliasAlive
    /\ (Usable \/ Fault\in {"MisalignedCell","OldTailSize","IgnoreFormat","ReadonlyAtomic"})
    /\ (~s.broadWrite \/ Fault="MixedWrite")
    /\ s'=[s EXCEPT !.atomicLoads=1, !.accessed=TRUE,
        !.layoutOK=Format=2 /\ TailBytes=80 /\ Cell%8=0 /\ Cell+8<=AuxBase+TailBytes,
        !.writableOK=Writable]
EndLoad == /\ s.atomicLoads=1 /\ s'=[s EXCEPT !.atomicLoads=0]
BeginCAS == /\ s.atomicWriters<2 /\ s.users>0 /\ s.aliasAlive /\ Usable
    /\ ((~s.broadRead /\ ~s.broadWrite) \/ Fault="MixedReader")
    /\ s'=[s EXCEPT !.atomicWriters=@+1]
EndCAS == /\ s.atomicWriters>0 /\ s'=[s EXCEPT !.atomicWriters=@-1]
BeginBroadRead == /\ ~s.broadRead /\ ~s.broadWrite
    /\ (s.atomicWriters=0 \/ Fault="MixedReader")
    /\ s'=[s EXCEPT !.broadRead=TRUE]
EndBroadRead == /\ s.broadRead /\ s'=[s EXCEPT !.broadRead=FALSE]
BeginBroadWrite == /\ ~s.broadRead /\ ~s.broadWrite /\ s.atomicWriters=0
    /\ ((s.users=0 /\ s.atomicLoads=0) \/ Fault="MixedWrite")
    /\ s'=[s EXCEPT !.broadWrite=TRUE]
EndBroadWrite == /\ s.broadWrite /\ s'=[s EXCEPT !.broadWrite=FALSE]
DropUsers == /\ s.users>0
    /\ ((s.atomicLoads=0 /\ s.atomicWriters=0) \/ Fault="EarlyUnprotect")
    /\ s'=[s EXCEPT !.users=0]
DropHostPin == /\ s.hostPin /\ s'=[s EXCEPT !.hostPin=FALSE]
Reuse == /\ ~s.reused /\ s.users=0
    /\ (~s.hostPin \/ Fault="IgnoreHostPin")
    /\ s'=[s EXCEPT !.generation=2, !.reused=TRUE]
Reenter == /\ s.users=0 /\ s.atomicLoads=0 /\ s.atomicWriters=0
    /\ s'=[s EXCEPT !.users=1,
        !.observed=IF Fault="StalePinAuthority" THEN s.observed ELSE s.generation]
RemapWriter == /\ ~s.remapped
    /\ s'=[s EXCEPT !.remapped=TRUE,
        !.aliasAlive=IF Fault="WriterAlias" THEN FALSE ELSE TRUE]
Reject == /\ ~Usable /\ ~s.rejected
    /\ s'=[s EXCEPT !.rejected=TRUE]
Next == BeginLoad \/ EndLoad \/ BeginCAS \/ EndCAS \/ BeginBroadRead
    \/ EndBroadRead \/ BeginBroadWrite \/ EndBroadWrite \/ DropUsers
    \/ DropHostPin \/ Reuse \/ Reenter \/ RemapWriter \/ Reject
Spec == Init /\ [][Next]_vars
AtomicLayout == s.layoutOK
AtomicStorageWritable == s.writableOK
NoMixedReadWrite == ~(s.broadRead /\ s.atomicWriters>0)
    /\ ~(s.broadWrite /\ (s.atomicLoads>0 \/ s.atomicWriters>0))
AtomicLifetime == (s.atomicLoads>0 \/ s.atomicWriters>0) =>
    s.users>0 /\ s.observed=s.generation /\ s.aliasAlive
HostPinProtected == ~(s.reused /\ s.hostPin)
NoAtomicWitness == ~s.accessed
NoConcurrentCASWitness == s.atomicWriters<2
NoReadReadWitness == ~(s.broadRead /\ s.atomicLoads>0)
NoRejectWitness == ~s.rejected
NoRemapAtomicWitness == ~(s.remapped /\ s.atomicLoads>0 /\ s.aliasAlive)
=============================================================================
