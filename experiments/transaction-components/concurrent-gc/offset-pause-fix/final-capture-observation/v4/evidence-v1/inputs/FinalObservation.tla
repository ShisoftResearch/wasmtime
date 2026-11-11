---------------- MODULE FinalObservation ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal, BadClass, NeedsUndo, Budget, GateUnits
VARIABLE s
vars == <<s>>
Classes == 1..5
(* Ordered initial gates: authority, all-version objects, typed nonobjects,
   undo obligations, maintenance. Reuse changes neither gate nor error order.
   Each gate requires GateUnits abstract primitive operations. Native work
   and byte accounting must justify each unit; this model is not a clock bound. *)
Init == s = [phase |-> "Observe", revision |-> 0, saved |-> -1,
  held |-> TRUE, readOnly |-> TRUE, cursor |-> 1, passed |-> {},
  scans |-> 0, facts |-> FALSE, uses |-> 0, rolled |-> FALSE,
  plan |-> FALSE, sealed |-> FALSE, retired |-> FALSE,
  failed |-> 0, stale |-> FALSE, unsafe |-> FALSE, crash |-> FALSE,
  changed |-> FALSE, refused |-> FALSE, reservationError |-> FALSE, gateDone |-> 0, lastWork |-> 0]
Fresh == s.held /\ s.readOnly /\ s.saved=s.revision
Check == Fresh \/ Fault="IgnoreFreshness"
         \/ (Fault="ReuseAfterReserve" /\ s.phase="Use" /\ s.plan)
Observe == /\ s.phase="Observe"
 /\ s'=[s EXCEPT !.phase="Validate", !.saved=s.revision, !.scans=@+1]
Take == IF Fault="HiddenBulk" THEN GateUnits-s.gateDone
        ELSE IF Budget < GateUnits-s.gateDone THEN Budget ELSE GateUnits-s.gateDone
Gate == /\ s.phase="Validate" /\ s.cursor<=5
 /\ IF ~Check THEN s'=[s EXCEPT !.phase="Rejected"]
     ELSE IF s.gateDone+Take < GateUnits
     THEN s'=[s EXCEPT !.gateDone=@+Take, !.lastWork=Take, !.stale=@ \/ ~Fresh]
     ELSE IF s.cursor=BadClass /\ ~(Fault="SkipObjectGate" /\ s.cursor=2)
     THEN s'=[s EXCEPT !.phase="Rejected", !.failed=s.cursor, !.lastWork=Take]
     ELSE s'=[s EXCEPT !.cursor=@+1, !.gateDone=0, !.lastWork=Take,
       !.passed=IF Fault="SkipObjectGate" /\ s.cursor=2 THEN @ ELSE @ \cup {s.cursor},
       !.stale=@ \/ ~Fresh]
Finish == /\ s.phase="Validate"
 /\ (s.cursor=6 \/ (Fault="PartialFacts" /\ s.cursor=3))
 /\ IF Check THEN s'=[s EXCEPT !.phase="Use", !.facts=TRUE,
        !.unsafe=@ \/ s.passed#Classes, !.stale=@ \/ ~Fresh]
     ELSE s'=[s EXCEPT !.phase="Rejected"]
Use == /\ s.phase="Use" /\ s.uses<3
 /\ IF Check /\ s.facts THEN s'=[s EXCEPT !.uses=@+1,
       !.rolled=IF s.uses=0 /\ Fault#"SkipUndo" THEN TRUE ELSE @,
       !.stale=@ \/ ~Fresh]
     ELSE s'=[s EXCEPT !.phase="Rejected"]
Reserve == /\ s.phase="Use" /\ s.uses=3
 /\ IF Check THEN s'=[s EXCEPT !.phase="Write", !.plan=TRUE,
      !.readOnly=FALSE, !.stale=@ \/ ~Fresh,
      !.unsafe=@ \/ (NeedsUndo /\ ~s.rolled)]
     ELSE s'=[s EXCEPT !.phase="Rejected"]
(* Pure preflight failure has no native registration/preparation effect and
   leaves the REAL observation valid; no local flag restores an invalid token. *)
ReserveRefuse == /\ s.phase="Use" /\ s.uses=3 /\ Fresh /\ ~s.refused
 /\ s'=[s EXCEPT !.refused=TRUE]
(* Registration/preparation can fail before publication; its invalidation
   survives the error. This read-only consumer must refuse reuse afterward. *)
ReserveError == /\ s.phase="Use" /\ s.uses=3 /\ Fresh /\ ~s.reservationError
 /\ s'=[s EXCEPT !.reservationError=TRUE, !.readOnly=FALSE,
      !.revision=@+1, !.plan=TRUE, !.uses=2]
Write == /\ s.phase="Write"
 /\ s'=[s EXCEPT !.phase=IF Fault="ReuseAfterReserve" THEN "Use" ELSE "Seal",
     !.revision=@+1, !.uses=IF Fault="ReuseAfterReserve" THEN 2 ELSE @,
     !.readOnly=FALSE]
Seal == /\ s.phase="Seal" /\ s'=[s EXCEPT !.phase="Retire", !.sealed=TRUE]
Retire == /\ s.phase="Retire" /\ s'=[s EXCEPT !.phase="Done", !.retired=TRUE]
Change == /\ s.phase \in {"Validate","Use"} /\ ~s.changed
 /\ s'=[s EXCEPT !.revision=@+1, !.changed=TRUE]
Crash == /\ s.phase \in {"Validate","Use","Write","Seal","Retire"} /\ ~s.crash
 /\ s'=[s EXCEPT !.phase="Recovery", !.facts=FALSE, !.held=FALSE,
      !.readOnly=FALSE, !.crash=TRUE]
Recover == /\ s.phase="Recovery"
 /\ s'=[s EXCEPT !.phase="Done", !.retired=s.sealed]
Next == ReserveRefuse \/ ReserveError \/ Observe \/ Gate \/ Finish \/ Use \/ Reserve \/ Write \/ Seal \/ Retire \/ Change \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
SafeReuse == ~s.stale /\ ~s.unsafe
Budgeted == s.lastWork <= Budget
SingleScan == s.scans<=1
ErrorBeforeEffect == s.failed#0 => (~s.plan /\ s.failed=BadClass)
DurableAuthority == s.retired => s.sealed
Witness == CASE Goal="Reuse" -> s.phase="Done" /\ ~s.crash /\ s.uses=3
 [] Goal="Undo" -> s.phase="Done" /\ ~s.crash /\ NeedsUndo /\ s.rolled
 [] Goal="RejectBad" -> s.failed=BadClass /\ BadClass#0
 [] Goal="RejectStale" -> s.changed /\ s.phase="Rejected"
 [] Goal="CrashBefore" -> s.phase="Done" /\ s.crash /\ ~s.sealed /\ ~s.retired
 [] Goal="CrashAfter" -> s.phase="Done" /\ s.crash /\ s.sealed /\ s.retired
 [] Goal="RetryPreflight" -> s.phase="Done" /\ ~s.crash /\ s.refused /\ s.sealed
 [] Goal="RejectReserveError" -> s.phase="Rejected" /\ s.reservationError
 [] OTHER -> FALSE
NotWitness == ~Witness
=============================================================
