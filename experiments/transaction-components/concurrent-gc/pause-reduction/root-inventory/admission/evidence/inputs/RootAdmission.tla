------------------------ MODULE RootAdmission ------------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Mode, Closed, Fault, Goal
VARIABLE s
vars == <<s>>
(* Input elements are full tagged words from transactional slots. ForeignGC
   represents an ordinary native word with the same low tag as a persistent
   direct ref: typed inventory must exclude it before codec classification. *)
Raw == {"PA","PA2","PB","VA","VU","Null","Scalar","Extern","ForeignGC"}
Inputs == UNION {[1..n -> Raw] : n \in 0..3}
Inventory(xs) == SelectSeq(xs,LAMBDA h: h#"ForeignGC" \/ Fault="ForeignInventory")
Persistent(h) == Mode="Offset" /\ h \in {"PA","PA2","PB","ForeignGC"}
Id(h) == CASE h \in {"PA","PA2","VA"} -> "A" [] h="PB" -> "B"
             [] OTHER -> "None"
Init == /\ \E xs \in Inputs:
            s=[input |-> Inventory(xs), frozen |-> Inventory(xs), i |-> 1,
               pc |-> "Start", gc |-> FALSE, mvcc |-> FALSE, pending |-> "None",
               pendingRaw |-> "Null", roots |-> {}, seen |-> {}, required |-> {},
               failed |-> FALSE, badPermit |-> FALSE, badClass |-> FALSE,
               spurious |-> FALSE, advance |-> FALSE, closed |-> Closed,
               failures |-> 0, calls |-> 0, skipped |-> 0]
Enter == /\ s.pc="Start"
         /\ s'=[s EXCEPT !.gc=TRUE, !.mvcc=TRUE, !.pc="Read"]
Read == /\ s.pc="Read" /\ s.i<=Len(s.input)
        /\ LET h==s.input[s.i]
               persistent==Persistent(h)
               skip==h \in s.seen
               allowed==s.gc /\ s.mvcc /\ ~(Fault="UserPermit" /\ s.closed)
           IN IF skip THEN s'=[s EXCEPT !.i=@+1, !.skipped=@+1]
              ELSE \E io \in BOOLEAN:
                LET ok==io /\ allowed /\ h#"ForeignGC"
                    ident==Id(h)
                IN /\ (IF Fault="UserPermit" THEN io ELSE TRUE)
                   /\ s'=[s EXCEPT !.calls=@+1,
                     !.badPermit=@ \/ ~s.gc \/ ~s.mvcc,
                     !.badClass=@ \/ (h="ForeignGC" /\ persistent),
                     !.spurious=@ \/ (persistent /\ io /\ ~allowed),
                     !.required=IF persistent /\ ident#"None" THEN @ \cup {ident} ELSE @,
                     !.failed=@ \/ (persistent /\ ~ok),
                     !.failures=IF persistent /\ ~ok THEN @+1 ELSE @,
                     !.pc=IF persistent /\ ~ok THEN
                            IF Fault="Swallow" THEN "Read" ELSE "Abort"
                          ELSE IF ident#"None" /\ (persistent \/ io) THEN "Normalize" ELSE "Read",
                     !.i=IF persistent /\ ~ok /\ Fault="Swallow" THEN @+1
                         ELSE IF ~(ident#"None" /\ (persistent \/ io)) THEN @+1 ELSE @,
                     !.pending=ident, !.pendingRaw=h]
Normalize == /\ s.pc="Normalize"
             /\ \E ok \in BOOLEAN:
                s'=[s EXCEPT !.pc=IF ok THEN "Read" ELSE "Abort",
                   !.failed=@ \/ ~ok,
                   !.roots=IF ok THEN @ \cup {s.pending} ELSE @,
                   !.seen=IF ok \/ Fault="EarlyCache" THEN @ \cup {s.pendingRaw} ELSE @,
                   !.i=IF ok THEN @+1 ELSE @]
Advance == /\ s.pc="Read" /\ s.i>Len(s.input)
           /\ s'=[s EXCEPT !.advance=TRUE, !.pc="Done"]
BeforePermit == /\ Fault="BeforePermit" /\ s.pc="Start"
                /\ s'=[s EXCEPT !.pc="Read"]
Spec == Init /\ [][Enter \/ Read \/ Normalize \/ Advance \/ BeforePermit]_vars
FailClosed == ~s.advance \/ (~s.failed /\ s.required \subseteq s.roots)
PermitReads == ~s.badPermit
TypedInventory == ~s.badClass
NoSpuriousUserFailure == ~s.spurious
SuccessCache == \A h \in s.seen: Id(h) \in s.roots
Frozen == s.input=s.frozen
Witness == CASE Goal="ClosedSuccess" -> s.advance /\ s.closed /\ s.roots#{}
             [] Goal="AbortPersistent" -> s.pc="Abort" /\ s.failures>0
             [] Goal="Dedup" -> s.advance /\ s.skipped>0
             [] Goal="OmitNonobjects" -> s.advance /\ Len(s.input)>0 /\ s.roots={}
             [] Goal="Distinct" -> s.advance /\ {"PA","PA2","PB"} \subseteq s.seen
             [] Goal="NormalizeAbort" -> s.pc="Abort" /\ s.failed /\ s.failures=0
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
