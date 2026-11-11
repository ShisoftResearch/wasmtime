---------------- MODULE CopyPreparation ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal, Budget, Units, BadGate
VARIABLE s
vars == <<s>>
Gates == 1..4
(* Selected authority/physical floors, ordinary global origin conflicts,
   certificate chains/serial floors, and complete cohort agreement.
   Source must refine each unit to actual ranged work, including joins. *)
Init == s=[phase |-> "Acquire", held |-> FALSE, stamp |-> 0, saved |-> 0,
 gate |-> 1, at |-> 0, passed |-> {}, work |-> 0, total |-> 0,
 copies |-> FALSE, reclaimed |-> FALSE, issuer |-> FALSE, bound |-> FALSE,
 writer |-> FALSE, changed |-> FALSE, refused |-> FALSE, unwound |-> FALSE,
 unsafe |-> FALSE, rejected |-> FALSE, attachedFault |-> FALSE]
Fresh == s.held /\ s.saved=s.stamp
Complete == s.passed=Gates
Acquire == /\ s.phase="Acquire"
 /\ s'=[s EXCEPT !.phase="Scan", !.held=TRUE, !.saved=s.stamp]
Take == IF Fault="HiddenBootstrap" THEN Units-s.at
 ELSE IF Budget < Units-s.at THEN Budget ELSE Units-s.at
Scan == /\ s.phase="Scan" /\ s.gate<=4
 /\ IF ~Fresh THEN s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
 ELSE IF s.at+Take<Units THEN
    s'=[s EXCEPT !.at=@+Take, !.work=Take, !.total=@+Take]
 ELSE IF s.gate=BadGate /\ Fault#"SkipConflict" THEN
    s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE, !.work=Take, !.total=@+Take]
 ELSE s'=[s EXCEPT !.gate=@+1, !.at=0, !.work=Take, !.total=@+Take,
    !.passed=@ \cup {s.gate}, !.unsafe=@ \/ s.gate=BadGate]
Finish == /\ s.phase="Scan" /\ (s.gate=5 \/ Fault="EarlyAttach")
 /\ s'=[s EXCEPT !.phase="Attach", !.work=0]
Attach == /\ s.phase="Attach"
 /\ IF Fresh \/ Fault="StaleAttach" THEN
    s'=[s EXCEPT !.phase="Bind", !.issuer=TRUE,
       !.unsafe=@ \/ ~Fresh \/ ~Complete]
 ELSE s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
(* Pure preflight refusal has no installation, permission or durable effects. *)
Refuse == /\ s.phase="Attach" /\ Fresh /\ ~s.refused
 /\ s'=[s EXCEPT !.refused=TRUE]
Bind == /\ s.phase="Bind"
 /\ IF Fresh THEN s'=[s EXCEPT !.phase="Ready", !.bound=TRUE, !.writer=TRUE]
 ELSE s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
AttachFailure == /\ s.phase="Bind" /\ ~s.attachedFault
 /\ s'=[s EXCEPT !.phase="Failed", !.attachedFault=TRUE]
Effect == /\ s.phase="Ready"
 /\ IF Fresh THEN s'=[s EXCEPT !.phase="Done", !.copies=TRUE, !.reclaimed=TRUE,
       !.unsafe=@ \/ ~Complete \/ ~s.issuer \/ ~s.bound \/ ~s.writer]
 ELSE s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
Change == /\ s.phase \in {"Scan","Attach","Bind","Ready"} /\ ~s.changed
 /\ s'=[s EXCEPT !.stamp=@+1, !.changed=TRUE]
Unwind == /\ s.phase \in {"Scan","Attach","Bind","Failed"}
 /\ s'=[s EXCEPT !.phase="Done", !.held=FALSE, !.writer=FALSE, !.unwound=TRUE,
       !.unsafe=@ \/ s.copies \/ s.reclaimed]
Next == Acquire \/ Scan \/ Finish \/ Attach \/ Refuse \/ Bind \/ AttachFailure \/ Effect \/ Change \/ Unwind
Spec == Init /\ [][Next]_vars
Safe == ~s.unsafe
Budgeted == s.work<=Budget
OnePass == s.total<=4*Units
NoEarlyEffect == (s.copies \/ s.reclaimed) => Complete /\ s.bound /\ s.issuer
Witness == CASE Goal="Success" -> s.copies /\ ~s.changed
 [] Goal="PreflightRetry" -> s.copies /\ s.refused
 [] Goal="RejectStale" -> s.changed /\ s.rejected /\ s.unwound
 [] Goal="RejectBad" -> BadGate#0 /\ s.rejected /\ s.unwound
 [] Goal="AttachUnwind" -> s.attachedFault /\ s.issuer /\ s.unwound /\ ~s.copies
 [] OTHER -> FALSE
NotWitness == ~Witness
========================================================
