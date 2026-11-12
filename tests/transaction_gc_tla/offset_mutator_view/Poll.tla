----------------------------- MODULE Poll -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, Budget
VARIABLE units, phase, turn
vars == <<units, phase, turn>>
Init == units = 0 /\ phase = "running" /\ turn = FALSE
Work == /\ phase = "running" /\ units < Budget
    /\ units' = units + 1 /\ UNCHANGED <<phase,turn>>
Handoff == /\ phase = "running" /\ units = Budget /\ Fault # "NoHandoff"
    /\ phase' = "parked" /\ UNCHANGED <<units,turn>>
Spin == /\ Fault = "NoHandoff" /\ phase = "running" /\ units = Budget
    /\ turn' = ~turn /\ UNCHANGED <<units,phase>>
Overrun == /\ Fault = "NoPoll" /\ phase = "running" /\ units = Budget
    /\ units' = units + 1 /\ UNCHANGED <<phase,turn>>
Next == Work \/ Handoff \/ Spin \/ Overrun
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
BudgetBounded == units <= Budget
EventuallyHandoff == <>(phase = "parked")
NoHandoffWitness == phase # "parked"
=============================================================================
