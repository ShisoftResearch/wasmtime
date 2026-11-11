---------------------- MODULE RetainedPreparation ----------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Budget, Start, Fault, Goal
VARIABLE s
vars == <<s>>
Private == {"Gather","Prepare"}
InitialPhase == IF Start="Handoff" THEN "Handoff" ELSE
                IF Start="Gather" THEN "Gather" ELSE "Prepare"
Limit == IF Budget=0 THEN 6 ELSE Budget
Eligible == Budget=1 /\ s.stage \in Private /\ s.stamp /\ s.owned /\ ~s.recovery
ChooseLight == Eligible \/ (Fault="SkipHandoff" /\ s.stage="Handoff")
               \/ (Fault="SkipFallback" /\ ~s.stamp)
               \/ (Fault="RecoveryLight" /\ s.recovery)
Init == s=[where |-> "Host", stage |-> InitialPhase, entry |-> InitialPhase,
   stamp |-> Start#"Fallback", owned |-> TRUE, recovery |-> Start="Recovery",
   snapshot |-> Start="Snapshot", pending |-> Start="Pending",
   visible |-> 1, ram |-> 1, history |-> {0,1}, baseline |-> 0,
   beforeHistory |-> {0,1}, beforeBaseline |-> 0,
   mode |-> "None", mvcc |-> FALSE, runtime |-> FALSE,
   fullThisCall |-> FALSE, traceOnly |-> FALSE, spent |-> 0, calls |-> 0,
   lightCalls |-> 0, fullCalls |-> 0, e |-> 0, f |-> 1,
   readOnly |-> FALSE, badFence |-> FALSE, badMutable |-> FALSE,
   badScope |-> FALSE, badPrivate |-> FALSE, badSuppression |-> FALSE,
   handedOff |-> FALSE, done |-> FALSE]
(* Changes occur only between sole-Store host calls; no simultaneous mutator.
   Snapshot/pending starts test refusal; end actions allow a later retry.
   New application versions are kept in history before a private admission. *)
Commit == /\ s.where="Host" /\ ~s.done /\ s.stamp /\ s.visible=1
          /\ s'=[s EXCEPT !.visible=2, !.ram=2, !.history=@ \cup {2}]
ReadOnly == /\ s.where="Host" /\ ~s.done /\ s.stamp /\ ~s.readOnly
            /\ s'=[s EXCEPT !.readOnly=TRUE]
EndSnapshot == /\ s.where="Host" /\ s.snapshot
               /\ s'=[s EXCEPT !.snapshot=FALSE]
EndPending == /\ s.where="Host" /\ s.pending
              /\ s'=[s EXCEPT !.pending=FALSE]
Enter == /\ s.where="Host" /\ ~s.done /\ s.calls<6
         /\ ((~s.snapshot /\ ~s.pending) \/ Fault="DropBarrier")
         /\ LET light==ChooseLight IN
            s'=[s EXCEPT !.where="Native", !.entry=s.stage, !.spent=0, !.calls=@+1,
               !.mode=IF light THEN "RetainedPreparation" ELSE "Full",
               !.mvcc=Fault#"DropBarrier", !.runtime=TRUE,
               !.fullThisCall=~light,
               !.traceOnly=(Fault="ConflateTrace" /\ light),
               !.badScope=@ \/ (light /\ ~Eligible),
               !.badFence=@ \/ s.snapshot \/ s.pending \/ Fault="DropBarrier",
               !.badSuppression=@ \/ (Fault="ConflateTrace" /\ light),
               !.beforeHistory=s.history, !.beforeBaseline=s.baseline,
               !.history=IF light THEN @ ELSE {s.visible},
               !.baseline=IF light THEN @ ELSE s.visible,
               !.lightCalls=@+IF light THEN 1 ELSE 0,
               !.fullCalls=@+IF light THEN 0 ELSE 1]
Work == /\ s.where="Native" /\ ~s.done /\ ~s.traceOnly
        /\ s.spent<(IF Fault="Fallthrough" THEN 6 ELSE Limit)
        /\ CASE s.stage="Gather" ->
                  s'=[s EXCEPT !.stage="Prepare", !.spent=@+1]
            [] s.stage="Prepare" ->
                  s'=[s EXCEPT !.stage="Handoff", !.spent=@+1,
                    !.badPrivate=@ \/ (s.mode="RetainedPreparation" /\
                         (s.history#s.beforeHistory \/ s.baseline#s.beforeBaseline))]
            [] s.stage="Handoff" ->
                  s'=[s EXCEPT !.stage="Tail", !.stamp=FALSE, !.spent=@+1,
                    !.handedOff=TRUE,
                    !.badMutable=@ \/ ~s.fullThisCall \/ ~s.mvcc \/ ~s.runtime]
            [] s.stage="Tail" ->
                  s'=[s EXCEPT !.done=TRUE, !.spent=@+1,
                    !.badMutable=@ \/ ~s.fullThisCall \/ ~s.mvcc \/ ~s.runtime]
Leave == /\ s.where="Native"
         /\ (s.spent>=(IF Fault="Fallthrough" THEN 6 ELSE Limit) \/ s.done)
         /\ s'=[s EXCEPT !.where="Host", !.mvcc=FALSE, !.runtime=FALSE]
Spec == Init /\ [][Commit \/ ReadOnly \/ EndSnapshot \/ EndPending \/ Enter \/ Work \/ Leave]_vars
Fenced == ~s.badFence
MutableFull == ~s.badMutable
PrivateScoped == ~s.badScope
PrivateHistory == ~s.badPrivate
CurrentAndViews == s.ram=s.visible /\ s.e=0 /\ s.f=1
PreparationNotTrace == ~s.badSuppression
Witness == CASE Goal="SkipThenFull" -> s.handedOff /\ s.lightCalls>0 /\ s.fullCalls>0
             [] Goal="LateVersion" -> s.handedOff /\ s.visible=2 /\ s.lightCalls>0
             [] Goal="ReadOnlyProgress" -> s.handedOff /\ s.readOnly /\ s.lightCalls>0
             [] Goal="FallbackFull" -> s.handedOff /\ Start="Fallback" /\ s.lightCalls=0
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
