---------------- MODULE IssuerInitialization ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal
VARIABLE s
vars == <<s>>
R == 1..2
Init == s=[phase |-> "Claim", owner |-> "None", captured |-> [r \in R |-> "None"],
 pins |-> FALSE, complete |-> FALSE, installed |-> FALSE, attached |-> FALSE,
 writer |-> FALSE, bound |-> FALSE, opHeld |-> FALSE, floor |-> 2,
 need |-> 3, pending |-> FALSE, changed |-> FALSE, refused |-> FALSE,
 failedAttach |-> FALSE, rejected |-> FALSE, effects |-> FALSE,
 unwound |-> FALSE, unsafe |-> FALSE, token |-> "Own"]
Exact == s.pins /\ s.owner="Own" /\ ~s.pending /\
 (\A r \in R: s.captured[r]=s.token)
Authorized == IF Fault="AnyCapture" THEN
 s.pins /\ s.owner="Own" /\ ~s.pending /\ (\A r \in R: s.captured[r]#"None")
 ELSE IF Fault="RequireUnclaimed" THEN (\A r \in R: s.captured[r]="None")
 ELSE Exact
Claim == /\ s.phase="Claim"
 /\ s'=[s EXCEPT !.phase="Acquire", !.owner="Own", !.pins=TRUE]
Acquire == /\ s.phase="Acquire"
 /\ s'=[s EXCEPT !.phase="Scan", !.captured=[r \in R |-> "Own"]]
Scan == /\ s.phase="Scan"
 /\ s'=[s EXCEPT !.phase="Issuer", !.complete=TRUE]
Refuse == /\ s.phase="Issuer" /\ ~s.refused
 /\ s'=[s EXCEPT !.refused=TRUE]
Install == /\ s.phase="Issuer"
 /\ IF Authorized /\ s.complete THEN
 s'=[s EXCEPT !.phase="Unlock", !.installed=TRUE, !.opHeld=TRUE,
    !.floor=IF Fault="RegressFloor" THEN 1 ELSE s.need,
    !.unsafe=@ \/ ~Exact]
 ELSE s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
Unlock == /\ s.phase="Unlock"
 /\ s'=[s EXCEPT !.phase="Runtime", !.opHeld=Fault="HoldLocks"]
Attach == /\ s.phase="Runtime"
 /\ IF Exact THEN s'=[s EXCEPT !.phase="Enable", !.attached=TRUE,
      !.unsafe=@ \/ s.opHeld]
 ELSE s'=[s EXCEPT !.phase="Failed", !.rejected=TRUE]
AttachFailure == /\ s.phase="Runtime"
 /\ s'=[s EXCEPT !.phase="Failed", !.failedAttach=TRUE]
Enable == /\ s.phase="Enable" /\ Exact /\ s.complete /\ s.attached
 /\ s'=[s EXCEPT !.phase="Bind", !.writer=TRUE]
Bind == /\ s.phase="Bind" /\ Exact
 /\ s'=[s EXCEPT !.phase="Ready", !.bound=TRUE]
BindFailure == /\ s.phase="Bind"
 /\ s'=[s EXCEPT !.phase="Failed", !.failedAttach=TRUE]
Effect == /\ s.phase="Ready" /\ Exact
 /\ s'=[s EXCEPT !.phase="Done", !.effects=TRUE,
      !.unsafe=@ \/ ~s.complete \/ ~s.attached \/ ~s.bound \/ ~s.writer]
EarlyWriter == /\ Fault="EarlyWriter" /\ s.phase="Scan"
 /\ s'=[s EXCEPT !.writer=TRUE]
Change == /\ s.phase \in {"Scan","Issuer"} /\ ~s.changed
 /\ \E k \in {"Capture","Owner","Pending"}:
 s'=[s EXCEPT !.changed=TRUE,
 !.captured=IF k="Capture" THEN [r \in R |-> IF r=2 THEN "Foreign" ELSE "Own"] ELSE @,
 !.owner=IF k="Owner" THEN "Foreign" ELSE @,
 !.pending=IF k="Pending" THEN TRUE ELSE @]
Unwind == /\ s.phase="Failed"
 /\ s'=[s EXCEPT !.phase="Done", !.writer=FALSE, !.bound=FALSE,
      !.captured=[r \in R |-> IF s.captured[r]="Own" THEN "None" ELSE s.captured[r]],
      !.unwound=TRUE]
Next == Claim \/ Acquire \/ Scan \/ Refuse \/ Install \/ Unlock \/ Attach \/ AttachFailure \/ Enable \/ Bind \/ BindFailure \/ Effect \/ EarlyWriter \/ Change \/ Unwind
Spec == Init /\ [][Next]_vars
Safe == ~s.unsafe
WriterAfterGates == s.writer => s.complete /\ s.installed /\ s.attached
NoLockInversion == s.phase \in {"Runtime","Enable","Bind","Ready"} => ~s.opHeld
MonotoneFloor == s.floor>=2
NoEffectOnFailure == s.unwound => ~s.effects /\ ~s.writer
Witness == CASE Goal="Success" -> s.effects
 [] Goal="Retry" -> s.effects /\ s.refused
 [] Goal="PartialAttachUnwind" -> s.unwound /\ s.installed /\ s.failedAttach /\ ~s.attached
 [] Goal="PartialBindUnwind" -> s.unwound /\ s.attached /\ s.failedAttach
 [] Goal="ForeignRejected" -> s.unwound /\ s.captured[2]="Foreign" /\ s.rejected
 [] Goal="LegacyBlocks" -> s.unwound /\ ~s.changed /\ s.rejected /\ ~s.installed
 [] OTHER -> FALSE
NotWitness == ~Witness
========================================================
