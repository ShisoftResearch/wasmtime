---------------------------- MODULE MappingCell ----------------------------
EXTENDS Integers
CONSTANT SharedLock
VARIABLES phase, writerLock, low, high, observed
vars == <<phase, writerLock, low, high, observed>>
Init == /\ phase = 0 /\ writerLock = FALSE /\ low = 0 /\ high = 0
        /\ observed = <<-1, -1>>
Acquire == /\ phase = 0 /\ phase' = 1 /\ writerLock' = TRUE
           /\ UNCHANGED <<low, high, observed>>
WriteLow == /\ phase = 1 /\ phase' = 2 /\ low' = 1
            /\ UNCHANGED <<writerLock, high, observed>>
WriteHigh == /\ phase = 2 /\ phase' = 3 /\ high' = 1
             /\ UNCHANGED <<writerLock, low, observed>>
Release == /\ phase = 3 /\ phase' = 4 /\ writerLock' = FALSE
           /\ UNCHANGED <<low, high, observed>>
Read == /\ (~SharedLock \/ ~writerLock)
        /\ observed' = <<low, high>>
        /\ UNCHANGED <<phase, writerLock, low, high>>
Next == Acquire \/ WriteLow \/ WriteHigh \/ Release \/ Read \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
CoherentCell == observed \in {<<-1, -1>>, <<0, 0>>, <<1, 1>>}
=============================================================================
