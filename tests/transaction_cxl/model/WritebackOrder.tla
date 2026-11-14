-------------------------- MODULE WritebackOrder --------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANT Fault
VARIABLE s
vars == <<s>>
Init == s = [visible |-> 0, durable |-> 0, pending |-> <<>>, next |-> 1,
             fenced |-> 0, high |-> 0]
Store == /\ s.next <= 2
         /\ s' = [s EXCEPT !.visible = s.next, !.next = @ + 1]
Flush == /\ s.visible > 0 /\ Len(s.pending) < 2
         /\ (IF s.pending = <<>> THEN TRUE ELSE s.pending[Len(s.pending)] < s.visible)
         /\ s' = [s EXCEPT !.pending = Append(@, s.visible)]
Drain == /\ Len(s.pending) > 0
         /\ \E i \in 1..Len(s.pending):
             /\ TRUE
             /\ s' = [s EXCEPT !.durable = IF Fault = "reorderSameWord" THEN s.pending[i]
                                       ELSE IF s.pending[i] > @ THEN s.pending[i] ELSE @,
                       !.high = IF s.pending[i] > @ THEN s.pending[i] ELSE @,
                       !.pending = SelectSeq(@, LAMBDA x: x # s.pending[i])]
Fence == /\ s.pending = <<>>
         /\ s' = [s EXCEPT !.fenced = s.durable]
Next == Store \/ Flush \/ Drain \/ Fence
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.visible \in 0..2 /\ s.durable \in 0..2
          /\ s.fenced \in 0..2 /\ s.high \in 0..2
NeverResurrect == s.durable = s.high
FenceNotWeakened == s.durable >= s.fenced
=============================================================================
