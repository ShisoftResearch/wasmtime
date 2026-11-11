---------------- MODULE CaptureObservation ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal
VARIABLE s
vars == <<s>>
Init == s=[phase |-> "Begin", owner |-> 1, backing |-> 1, revision |-> 0,
  session |-> 1, held |-> TRUE, image |-> 0, observed |-> -1,
  tokenOwner |-> 0, tokenBacking |-> 0, tokenRevision |-> 0,
  tokenSession |-> 0, tokenImage |-> -1, tokenStage |-> "None",
  scans |-> 0, uses |-> 0, linear |-> FALSE, plan |-> -1,
  dirty |-> FALSE, sealed |-> FALSE, retired |-> FALSE,
  crash |-> FALSE, rejected |-> FALSE, acceptedStale |-> FALSE]
Observe == /\ s.phase="Begin" /\ s.held
 /\ s'=[s EXCEPT !.phase="Read", !.observed=s.image, !.scans=@+1,
    !.tokenOwner=s.owner, !.tokenBacking=s.backing,
    !.tokenRevision=s.revision, !.tokenSession=s.session,
    !.tokenImage=s.image, !.tokenStage="ReadOnly"]
Matches == (s.held \/ Fault="IgnoreExclusion")
 /\ (s.tokenOwner=s.owner \/ Fault="IgnoreOwner")
 /\ (s.tokenBacking=s.backing \/ Fault="IgnoreBacking")
 /\ (s.tokenRevision=s.revision \/ Fault="IgnoreRevision")
 /\ (s.tokenSession=s.session \/ Fault="IgnoreSession")
 /\ (s.tokenStage="ReadOnly" \/ Fault="ReuseAfterWrite")
Fresh == s.held /\ s.tokenOwner=s.owner /\ s.tokenBacking=s.backing
 /\ s.tokenRevision=s.revision /\ s.tokenSession=s.session
 /\ s.tokenImage=s.image /\ s.tokenStage="ReadOnly"
Use == /\ s.phase="Read" /\ s.uses<3
 /\ IF Matches THEN s'=[s EXCEPT !.uses=@+1, !.acceptedStale=@ \/ ~Fresh,
       !.linear=TRUE]
    ELSE s'=[s EXCEPT !.phase="Rejected", !.rejected=TRUE]
Assemble == /\ s.phase="Read" /\ s.uses=3
 /\ IF Matches /\ (s.linear \/ Fault="SkipLinear") THEN
       s'=[s EXCEPT !.phase="Reserve", !.plan=s.observed,
         !.tokenStage="Consumed", !.acceptedStale=@ \/ ~Fresh]
    ELSE s'=[s EXCEPT !.phase="Rejected", !.rejected=TRUE]
(* Native writes are permitted only after observation has been consumed.
   They cannot reenter read-only validation with that token. *)
Write == /\ s.phase="Reserve"
 /\ s'=[s EXCEPT !.phase=IF Fault="ReuseAfterWrite" THEN "Read" ELSE "Publish",
       !.image=@+1, !.dirty=TRUE,
       !.uses=IF Fault="ReuseAfterWrite" THEN 2 ELSE @]
Seal == /\ s.phase="Publish"
 /\ s'=[s EXCEPT !.phase="Retire", !.sealed=TRUE]
Retire == /\ s.phase="Retire"
 /\ s'=[s EXCEPT !.phase="Done", !.retired=TRUE]
Crash == /\ ~s.crash /\ s.phase \in {"Read","Reserve","Publish","Retire"}
 /\ s'=[s EXCEPT !.phase="Recovery", !.crash=TRUE,
      !.tokenStage="Lost", !.held=FALSE,
      !.retired=IF Fault="EarlyRecoveryRetire" THEN s.dirty ELSE @]
Recover == /\ s.phase="Recovery"
 /\ s'=[s EXCEPT !.phase="Done", !.retired=s.sealed]
Invalidate == /\ s.phase="Read" /\ s.uses=1 /\ ~s.rejected
 /\ CASE Fault="IgnoreOwner" /\ s.owner=1 -> s'=[s EXCEPT !.owner=2]
      [] Fault="IgnoreBacking" /\ s.backing=1 -> s'=[s EXCEPT !.backing=2]
      [] Fault="IgnoreRevision" /\ s.revision=0 -> s'=[s EXCEPT !.revision=1]
      [] Fault="IgnoreSession" /\ s.session=1 -> s'=[s EXCEPT !.session=2]
      [] Fault="IgnoreExclusion" /\ s.held -> s'=[s EXCEPT !.held=FALSE]
      [] Fault="UntrackedNativeWrite" /\ s.image=0 -> s'=[s EXCEPT !.image=1]
      [] Fault="CheckedRevision" /\ s.revision=0 -> s'=[s EXCEPT !.revision=1]
      [] OTHER -> FALSE
Next == Observe \/ Use \/ Assemble \/ Write \/ Seal \/ Retire \/ Crash \/ Recover \/ Invalidate
Spec == Init /\ [][Next]_vars
FreshReuse == ~s.acceptedStale
OneObservation == s.scans<=1
SealBeforeRetire == s.retired => s.sealed
Witness == CASE Goal="Reuse" -> s.phase="Done" /\ ~s.crash /\ s.uses=3 /\ s.scans=1
 [] Goal="CrashBeforeSeal" -> s.phase="Done" /\ s.crash /\ s.dirty /\ ~s.retired
 [] Goal="CrashAfterSeal" -> s.phase="Done" /\ s.crash /\ s.retired
 [] Goal="RejectRevision" -> s.rejected
 [] OTHER -> FALSE
NotWitness == ~Witness
=============================================================
