-------------------------- MODULE OngoingCalls --------------------------
EXTENDS Naturals
CONSTANT Fault
ASSUME Fault \in {"none", "skip-post"}
\* No call quota: values toggle so the full graph includes infinitely many
\* offered, committed, rooted and delivered outer calls. Physical space and
\* errors/recovery are separate components, not silently assumed away here.
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "mark", host |-> "boundary", cursor |-> 0,
             value |-> 0, owed |-> FALSE, event |-> "Init"]
Begin == /\ s.host = "boundary" /\ s.phase # "F"
         /\ s' = [s EXCEPT !.host = "guest", !.event = "Begin"]
Commit == /\ s.host = "guest"
          /\ s' = [s EXCEPT !.host = "unrooted", !.value = 1 - @,
               !.owed = s.phase = "mark", !.event = "Commit"]
Root == /\ s.host = "unrooted"
        /\ s' = [s EXCEPT !.host = "rooted", !.event = "RootReturn"]
Deliver == /\ s.host = "rooted" /\ (~s.owed \/ Fault = "skip-post")
           /\ s' = [s EXCEPT !.host = "boundary", !.event = "Deliver"]
Mark == /\ s.phase = "mark" /\ s.host \in {"boundary", "rooted"}
        /\ s' = [s EXCEPT !.cursor = @ + 1,
             !.phase = IF s.cursor = 1 THEN "F" ELSE "mark",
             !.owed = FALSE, !.event = "MarkSlice"]
Seal == /\ s.phase = "F" /\ s.host = "boundary"
        /\ s' = [s EXCEPT !.phase = "done", !.event = "Seal"]
Next == Begin \/ Commit \/ Root \/ Deliver \/ Mark \/ Seal
Spec == Init /\ [][Next]_vars /\ WF_vars(Begin) /\ WF_vars(Commit)
        /\ WF_vars(Root) /\ WF_vars(Deliver) /\ WF_vars(Mark) /\ WF_vars(Seal)
TypeOK == /\ s.phase \in {"mark", "F", "done"} /\ s.cursor \in 0..2
          /\ s.host \in {"boundary", "guest", "unrooted", "rooted"}
          /\ s.value \in 0..1 /\ s.owed \in BOOLEAN
SealExclusive == s.phase = "F" => s.host # "guest"
Completes == <>(s.phase = "done")
CallsKeepReturning == []<>(s.event = "Deliver")
=============================================================================
