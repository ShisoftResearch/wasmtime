-------------------------- MODULE ReadOnlyCommit --------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLE s
vars == <<s>>
Init == s=[phase |-> "Enter", current |-> 0, observed |-> 0, lock |-> FALSE,
           effects |-> "None", wounded |-> FALSE, terminal |-> FALSE,
           committed |-> FALSE, binding |-> FALSE]
Stage == /\ s.phase="Enter" /\ s.effects="None"
         /\ \E effect \in {"Global","Object","Allocation","ExistingBinding"}:
              s'=[s EXCEPT !.effects=effect]
OtherWrite == /\ s.phase="Enter" /\ ~s.lock /\ s.current=0
              /\ s'=[s EXCEPT !.current=1]
Certify == /\ s.phase="Enter"
           /\ s'=[s EXCEPT !.phase="Validate", !.lock=TRUE]
Validate == /\ s.phase="Validate"
            /\ s'=[s EXCEPT !.phase=IF s.current=s.observed \/ Fault="SkipValidation"
                                      THEN "Validated" ELSE "Abort"]
Wound == /\ s.phase \in {"Enter","Validate","Validated"} /\ ~s.terminal /\ ~s.wounded
         /\ s'=[s EXCEPT !.wounded=TRUE]
Terminal == /\ s.phase="Validated"
            /\ s'=[s EXCEPT !.phase=IF s.wounded THEN "Abort" ELSE "Complete",
                               !.terminal=~s.wounded]
SkipTerminal == /\ Fault="SkipTerminal" /\ s.phase="Validated"
                /\ s'=[s EXCEPT !.phase="Complete"]
Complete == /\ s.phase="Complete"
            /\ s'=[s EXCEPT !.phase=IF s.effects="None" \/ Fault="AllowEffects" THEN "Done" ELSE "Full",
                               !.committed=(s.effects="None" \/ Fault="AllowEffects")]
Next == Stage \/ OtherWrite \/ Certify \/ Validate \/ Wound \/ Terminal \/ SkipTerminal \/ Complete
Spec == Init /\ [][Next]_vars
SnapshotValidated == s.committed => s.current=s.observed
TerminalValidated == s.committed => s.terminal /\ ~s.wounded
NoLostEffects == s.committed => s.effects="None"
NoBinding == ~s.binding
NoReadOnlyWitness == ~s.committed
=============================================================================
