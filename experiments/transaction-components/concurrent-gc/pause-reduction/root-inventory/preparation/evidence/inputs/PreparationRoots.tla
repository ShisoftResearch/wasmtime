----------------------- MODULE PreparationRoots -----------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Budget, Start, Fault, Goal
VARIABLE s
vars == <<s>>
Private == {"Gather","Prepare"}
Limit == IF Budget=0 THEN 6 ELSE Budget
EffectiveLimit == IF Fault="Fallthrough" /\ Budget=1 THEN 6 ELSE Limit
NeedRoots == s.phase="Capture" \/
    (s.stamp /\ ~(Budget=1 /\ s.phase \in Private))
Enumerate == NeedRoots
    /\ ~(Fault="MissingHandoff" /\ s.phase="Handoff")
    /\ ~(Fault="SkipLarge" /\ s.phase \in Private)
    /\ ~(Fault="SkipCapture" /\ s.phase="Capture")
Init == s=[where |-> "Host", phase |-> Start, stamp |-> Start#"Closed",
           roots |-> {1}, rootEpoch |-> 0, args |-> {}, frozen |-> {1},
           calls |-> 0, spent |-> 0, enumerated |-> FALSE,
           inventories |-> 0, omitted |-> FALSE, prepPassed |-> FALSE,
           changedDuringPrep |-> FALSE, checkedHandoff |-> FALSE,
           largeFresh |-> FALSE, captured |-> FALSE, closedReuse |-> FALSE,
           badCapture |-> FALSE, badHandoff |-> FALSE, badFrozen |-> FALSE,
           done |-> FALSE]
(* Host changes are permitted only BETWEEN native invocations while private
   preparation still admits execution. Within a call the Store remains owned. *)
HostChange == /\ s.where="Host" /\ ~s.done /\ s.stamp /\ s.rootEpoch=0
              /\ s'=[s EXCEPT !.roots={1,2}, !.rootEpoch=1,
                    !.changedDuringPrep=s.prepPassed]
Enter == /\ s.where="Host" /\ ~s.done /\ s.calls<6
         /\ s'=[s EXCEPT !.where="Native", !.spent=0, !.calls=@+1,
                 !.args=IF Enumerate THEN s.roots ELSE {},
                 !.enumerated=Enumerate,
                 !.inventories=@+IF Enumerate THEN 1 ELSE 0,
                 !.omitted=@ \/ (s.stamp /\ Budget=1 /\ s.phase \in Private /\ ~Enumerate)]
Work == /\ s.where="Native" /\ ~s.done /\ s.spent<EffectiveLimit
        /\ CASE s.phase="Capture" ->
                   s'=[s EXCEPT !.spent=@+1, !.phase="Gather",
                        !.frozen=s.args, !.captured=TRUE,
                        !.badCapture=@ \/ s.args#s.roots]
            [] s.phase="Gather" ->
                   s'=[s EXCEPT !.spent=@+1, !.phase="Prepare", !.prepPassed=TRUE]
            [] s.phase="Prepare" ->
                   s'=[s EXCEPT !.spent=@+1, !.phase="Handoff", !.prepPassed=TRUE]
            [] s.phase="Handoff" ->
                   s'=[s EXCEPT !.spent=@+1, !.phase="Closed", !.stamp=FALSE,
                       !.checkedHandoff=TRUE,
                       !.badHandoff=@ \/ (s.stamp /\ s.args#s.roots),
                       !.frozen=IF s.stamp THEN s.args ELSE @,
                       !.largeFresh=(Budget#1 /\ s.enumerated /\ s.args=s.roots)]
            [] s.phase="Closed" ->
                   s'=[s EXCEPT !.spent=@+1, !.done=TRUE,
                       !.badFrozen=@ \/ s.frozen#s.roots,
                       !.closedReuse=~s.enumerated]
Leave == /\ s.where="Native" /\ (s.spent>=EffectiveLimit \/ s.done)
         /\ s'=[s EXCEPT !.where="Host"]
Spec == Init /\ [][HostChange \/ Enter \/ Work \/ Leave]_vars
CaptureFresh == ~s.badCapture
HandoffFresh == ~s.badHandoff
FrozenStable == ~s.badFrozen
OneSliceBoundary == Budget=1 /\ Fault#"Fallthrough" => s.spent<=1
Witness == CASE Goal="OmittedPrep" -> s.done /\ s.omitted /\ s.checkedHandoff
             [] Goal="RootChange" -> s.done /\ s.omitted /\ s.changedDuringPrep
             [] Goal="LargeFresh" -> s.done /\ s.largeFresh
             [] Goal="ClosedReuse" -> s.done /\ s.closedReuse /\ Start="Closed"
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
