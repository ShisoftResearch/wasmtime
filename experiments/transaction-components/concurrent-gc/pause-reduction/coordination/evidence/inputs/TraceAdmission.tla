----------------------- MODULE TraceAdmission -----------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, Goal, Start
VARIABLE s
vars == <<s>>
(* This is a phase/capability proof, not a proof of MVCC storage or GC tracing.
   E is owned and immutable; histories remain intact on trace-only admission.
   Every path to F/cleanup must leave this route and re-enter Full admission. *)
Init == s=[phase |-> "Enter", mode |-> "None", ownedE |-> Start#"Recovery",
           recovery |-> Start="Recovery", slices |-> 0, barrier |-> FALSE,
           full |-> FALSE, history |-> {0,1}, snapshots |-> IF Start="Snapshot" THEN {0} ELSE {},
           pending |-> Start="Pending", rebaseCount |-> 0, skipped |-> FALSE,
           e |-> 0, destructive |-> FALSE, admittedActive |-> FALSE]
EnterTrace == /\ s.phase="Enter"
              /\ ((s.ownedE /\ ~s.recovery) \/ Fault="RecoverySkip")
              /\ ((s.snapshots={} /\ ~s.pending) \/ Fault="DropBarrier")
              /\ s'=[s EXCEPT !.phase="Trace", !.mode="TraceOnly", !.skipped=TRUE,
                  !.barrier=TRUE, !.admittedActive=(s.snapshots#{} \/ s.pending)]
Trace == /\ s.phase="Trace" /\ s.slices<2
         /\ s'=[s EXCEPT !.slices=@+1,
               !.history=IF Fault="ClearDuringTrace" THEN {1} ELSE @]
Boundary == /\ s.phase="Trace" /\ s.slices=2
            /\ s'=[s EXCEPT !.phase=IF Fault="CrossBoundary" THEN "Cleanup" ELSE "Reenter",
                              !.barrier=FALSE]
Full == /\ s.phase \in {"Enter","Reenter"}
        /\ s.snapshots={} /\ ~s.pending
        /\ s'=[s EXCEPT !.phase="Cleanup", !.mode="Full", !.barrier=TRUE,
                    !.full=TRUE, !.rebaseCount=@+1, !.history={1}]
Cleanup == /\ s.phase="Cleanup"
           /\ s'=[s EXCEPT !.phase="Done", !.destructive=TRUE]
EndSnapshot == /\ 0 \in s.snapshots /\ s.phase="Enter"
               /\ s'=[s EXCEPT !.snapshots={}]
EndPending == /\ s.pending /\ s.phase="Enter"
              /\ s'=[s EXCEPT !.pending=FALSE]
Next == EnterTrace \/ Trace \/ Boundary \/ Full \/ Cleanup \/ EndSnapshot \/ EndPending
Spec == Init /\ [][Next]_vars
NoActiveAdmission == ~s.admittedActive
OwnedRoute == s.mode="TraceOnly" => s.ownedE /\ ~s.recovery
HistoryPreserved == s.mode="TraceOnly" => s.history={0,1}
DestructiveRebased == s.destructive => s.full /\ s.barrier /\ s.mode="Full"
ImmutableE == s.e=0
TraceWorkSkipped == s.mode="TraceOnly" => s.rebaseCount=0
Witness == CASE Goal="SkipThenFull" -> s.phase="Done" /\ s.skipped /\ s.rebaseCount=1
             [] Goal="WaitSnapshot" -> Start="Snapshot" /\ s.phase="Done" /\ s.snapshots={}
             [] Goal="RecoveryFull" -> Start="Recovery" /\ s.phase="Done" /\ ~s.skipped
             [] OTHER -> FALSE
NotWitness == ~Witness
=====================================================================
