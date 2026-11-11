----------------------------- MODULE TraceRoots -----------------------------
EXTENDS Naturals
CONSTANTS Fault, Bounded
VARIABLE s
vars == <<s>>
Enumerate == Fault="AlwaysTrace" \/ s.phase \in {"Idle","ReadyF"}
             \/ (s.phase="Trace" /\ ~Bounded /\ Fault#"SkipUnbounded")
Init == s=[phase |-> "Idle", roots |-> {1}, e |-> {}, f |-> {}, calls |-> 0,
           closeSteps |-> 0, enumeratedTrace |-> FALSE,
           skippedTrace |-> FALSE, changedReady |-> FALSE]
ChangeRoot == /\ (s.phase \in {"Trace","ReadyF"}
                   \/ (Fault="OpenClose" /\ s.phase="Close"))
              /\ s.roots={1}
              /\ s'=[s EXCEPT !.roots={1,2}, !.changedReady=s.phase="ReadyF"]
Call == /\ s.phase#"Done" /\ s.calls<10
        /\ LET enumerate == Enumerate /\ ~(Fault="SkipReady" /\ s.phase="ReadyF")
               handles == IF enumerate THEN s.roots ELSE {}
               closeNow == s.phase="ReadyF" \/ (s.phase="Trace" /\ (~Bounded \/ Fault="Fallthrough"))
           IN s'=[s EXCEPT !.calls=@+1,
             !.enumeratedTrace=@ \/ (enumerate /\ Bounded /\ s.phase="Trace"),
             !.skippedTrace=@ \/ (~enumerate /\ Bounded /\ s.phase="Trace"),
             !.e=IF s.phase="Idle" THEN handles ELSE @,
             !.f=IF closeNow THEN handles ELSE @,
             !.closeSteps=IF s.phase="Close" THEN @+1 ELSE @,
             !.phase=CASE s.phase="Idle" -> "Capture"
                      [] s.phase="Capture" -> "Trace"
                      [] closeNow -> "Close"
                      [] s.phase="Trace" -> "ReadyF"
                      [] s.phase="Close" -> IF s.closeSteps=2 THEN "Reclaim" ELSE @
                      [] OTHER -> "Done"]
Next == Call \/ ChangeRoot
Spec == Init /\ [][Next]_vars
InitialRoots == s.phase#"Idle" => s.e={1}
FinalRoots == s.phase \in {"Close","Reclaim","Done"} => s.roots \subseteq s.f
NoTraceEnumeration == ~s.enumeratedTrace
NoSkipWitness == ~(s.phase="Done" /\ s.skippedTrace)
NoReadyRootWitness == ~(s.phase="Done" /\ s.changedReady /\ s.f={1,2})
=============================================================================
