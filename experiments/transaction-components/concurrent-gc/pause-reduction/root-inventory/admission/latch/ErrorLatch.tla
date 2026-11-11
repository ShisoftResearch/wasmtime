--------------------------- MODULE ErrorLatch ---------------------------
EXTENDS Naturals
CONSTANTS Pending, Fault, Goal
VARIABLE s
vars == <<s>>
Init == s=[pc |-> "Host", pending |-> Pending, phase |-> IF Pending THEN "Open" ELSE "None",
           gc |-> FALSE, error |-> FALSE, advanced |-> FALSE, proof |-> 0]
Enter == /\ s.pc="Host" /\ s'=[s EXCEPT !.gc=TRUE, !.pc="Close"]
Close == /\ s.pc="Close"
         /\ s'=[s EXCEPT !.pc="Resolve",
            !.pending=IF Fault="InventFreshPending" THEN TRUE ELSE @,
            !.phase=IF s.phase="Open" /\ Fault#"OmitClose" THEN "Exclusive" ELSE @]
Error == /\ s.pc="Resolve"
         /\ s'=[s EXCEPT !.error=TRUE, !.pc="Unwind",
                    !.advanced=Fault="AdvanceOnError",
                    !.proof=IF Fault="AdvanceOnError" THEN @+1 ELSE @]
Drop == /\ s.pc="Unwind" /\ s'=[s EXCEPT !.gc=FALSE, !.pc="Returned"]
Spec == Init /\ [][Enter \/ Close \/ Error \/ Drop]_vars
UserAllowed == ~s.gc /\ (~s.pending \/ s.phase="Open")
NoAdvance == ~s.error \/ (~s.advanced /\ s.proof=0)
PendingStaysClosed == ~(s.pc="Returned" /\ Pending) \/ ~UserAllowed
FreshPreserved == ~(s.pc="Returned" /\ ~Pending) \/ (~s.pending /\ UserAllowed)
Witness == CASE Goal="FreshAllowed" -> s.pc="Returned" /\ ~Pending /\ UserAllowed
             [] Goal="PendingBlocked" -> s.pc="Returned" /\ Pending /\ ~UserAllowed
             [] OTHER -> FALSE
NotWitness == ~Witness
=============================================================================
