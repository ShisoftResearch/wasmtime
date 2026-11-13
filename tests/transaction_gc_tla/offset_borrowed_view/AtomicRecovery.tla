----------------------------- MODULE AtomicRecovery -----------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANT Fault
Nodes == 1..4
VARIABLE s
vars == <<s>>
Init == s=[mode |-> "live", open |-> TRUE, published |-> {1}, durable |-> {1},
    lp |-> {1}, committed |-> {1}, forward |-> [n\in Nodes |-> 0],
    selected |-> {1}, repaired |-> FALSE]
Append2 == /\ s.mode="live" /\ 2\notin s.published
    /\ s'=[s EXCEPT !.published=@\cup{2}, !.forward[1]=2]
Append3 == /\ s.mode="live" /\ 2\in s.published /\ 3\notin s.published
    /\ s'=[s EXCEPT !.published=@\cup{3}, !.forward[2]=3]
Flush(n) == /\ s.mode="live" /\ n\in s.published\s.durable
    /\ (n=2 \/ 2\in s.durable)
    /\ s'=[s EXCEPT !.durable=@\cup{n}]
LP(n) == /\ s.mode="live" /\ n\in s.published\s.lp
    /\ ((n\in s.durable /\ (n=2 \/ 2\in s.durable)) \/ Fault="SkipDependencies")
    /\ s'=[s EXCEPT !.lp=@\cup{n}]
Commit(n) == /\ s.mode="live" /\ n\in s.published\s.committed
    /\ (n\in s.lp \/ Fault="CommitBeforeLP")
    /\ s'=[s EXCEPT !.committed=@\cup{n}]
Crash == /\ s.mode="live"
    /\ s'=[s EXCEPT !.mode="crashed", !.open=FALSE,
        !.forward[1]=4]
(* Saved words are deliberately corrupt. The independent immutable canonical
   predecessor order is 1<-2<-3; 4 is same-ID historical E, never a live hop. *)
Recover == /\ s.mode="crashed"
    /\ LET selected==s.durable
           tip==IF 3\in selected THEN 3 ELSE IF 2\in selected THEN 2 ELSE 1
           rebuilt==[n\in Nodes |-> IF n\in selected /\ n#tip THEN tip ELSE 0]
       IN s'=[s EXCEPT !.mode="ready", !.selected=selected,
           !.forward=IF Fault="TrustCells" THEN s.forward ELSE rebuilt,
           !.committed=s.lp, !.repaired=TRUE]
Open == /\ (s.mode="ready" \/ Fault="EarlyOpen") /\ ~s.open
    /\ s'=[s EXCEPT !.open=TRUE]
Next == Append2 \/ Append3 \/ (\E n\in {2,3}: Flush(n) \/ LP(n) \/ Commit(n))
    \/ Crash \/ Recover \/ Open
Spec == Init /\ [][Next]_vars
LPDependencies == s.lp\subseteq s.durable /\ (3\in s.lp => 2\in s.durable)
DecisionsHaveLP == s.committed\subseteq s.lp
AdmissionAfterRepair == s.mode#"live" /\ s.open => s.repaired
RecoveredCellsCanonical == s.repaired => \A n\in s.selected :
    s.forward[n]=0 \/ (s.forward[n]\in s.selected /\ s.forward[n]>n)
OldSnapshotBodyRetained == s.repaired => 1\in s.selected
NoRecoveryWitness == ~s.repaired
NoPendingRecoveryWitness == ~(s.repaired /\ \E n\in s.selected : n\notin s.committed)
NoOpenWitness == ~(s.open /\ s.repaired)
=============================================================================
