-------------------------- MODULE RootInventory --------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLE s
vars == <<s>>
NeedsRoots == s.phase \in {"Idle", "Trace"}
Init == s = [phase |-> "Idle", roots |-> {1}, e |-> {}, f |-> {},
             calls |-> 0, closeSteps |-> 0, enumeratedClosed |-> FALSE,
             skippedClosed |-> FALSE]
ChangeRoot == /\ s.phase = "Trace" /\ s.roots = {1}
              /\ s' = [s EXCEPT !.roots = {1, 2}]
UnsafeChange == /\ Fault = "OpenClose" /\ s.phase = "Close"
                /\ s.roots = {1}
                /\ s' = [s EXCEPT !.roots = {1, 2}]
Call == /\ s.phase # "Done" /\ s.calls < 8
        /\ LET enumerate == IF Fault = "AlwaysEnumerate" THEN TRUE
                            ELSE IF Fault = "SkipTrace" THEN s.phase = "Idle"
                            ELSE NeedsRoots
               handles == IF enumerate THEN s.roots ELSE {}
           IN s' = [s EXCEPT
             !.calls = @ + 1,
             !.enumeratedClosed = @ \/ (enumerate /\ s.phase \in {"Capture","Close","Reclaim"}),
             !.skippedClosed = @ \/ (~enumerate /\ s.phase = "Close"),
             !.e = IF s.phase = "Idle" THEN handles ELSE @,
             !.f = IF s.phase = "Trace" THEN handles ELSE @,
             !.closeSteps = IF s.phase = "Close" THEN @ + 1 ELSE @,
             !.phase = CASE s.phase = "Idle" -> "Capture"
                        [] s.phase = "Capture" -> "Trace"
                        [] s.phase = "Trace" -> "Close"
                        [] s.phase = "Close" -> IF s.closeSteps = 2 THEN "Reclaim" ELSE @
                        [] OTHER -> "Done"]
Next == Call \/ ChangeRoot \/ UnsafeChange
Spec == Init /\ [][Next]_vars
InitialRoots == s.phase # "Idle" => s.e = {1}
FinalRoots == s.phase \in {"Close","Reclaim","Done"} => s.roots \subseteq s.f
NoClosedEnumeration == ~s.enumeratedClosed
NoReuseWitness == ~s.skippedClosed
=============================================================================
