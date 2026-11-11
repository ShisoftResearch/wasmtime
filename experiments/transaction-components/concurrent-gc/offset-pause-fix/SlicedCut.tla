----------------------- MODULE SlicedCut -----------------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal, Budget
VARIABLE s
vars == <<s>>
Slots == 1..3
Blank == [i \in Slots |-> -1]
Init == s=[phase |-> "Start", current |-> [i \in Slots |-> 0],
 pub |-> 0, authority |-> 0, backing |-> 0,
 cutPub |-> 0, cutAuthority |-> 0, cutBacking |-> 0,
 observed |-> Blank, next |-> 1, open |-> TRUE, retries |-> 0,
 fallback |-> FALSE, spent |-> 0, pinned |-> TRUE,
 sealed |-> FALSE, retired |-> FALSE, crash |-> FALSE,
 staleApplied |-> FALSE, unsafeRead |-> FALSE, overlap |-> FALSE, progress |-> 0]
Matches == (s.pub=s.cutPub \/ Fault="IgnorePublication")
 /\ (s.authority=s.cutAuthority \/ Fault="IgnoreAuthority")
 /\ (s.backing=s.cutBacking \/ Fault="IgnoreBacking")
Restart == [s EXCEPT !.phase="Start", !.next=1, !.observed=Blank,
 !.retries=@+1, !.fallback=(s.retries>=1), !.open=(s.retries<1)]
Start == /\ s.phase="Start"
 /\ s'=[s EXCEPT !.phase="Scan", !.cutPub=s.pub,
    !.cutAuthority=s.authority, !.cutBacking=s.backing,
    !.observed=Blank, !.next=1, !.spent=0]
Commit == /\ s.open /\ s.pub<2
 /\ \E i \in Slots : s'=[s EXCEPT !.current[i]=@+1,
      !.pub=@+1, !.overlap=@ \/ s.phase="Scan"]
Authority == /\ s.open /\ s.authority=0
 /\ s'=[s EXCEPT !.authority=1]
Backing == /\ s.open /\ s.backing=0
 /\ s'=[s EXCEPT !.backing=1]
Scan == /\ s.phase="Scan" /\ s.next<=3
 /\ IF ~Matches /\ Fault#"CheckOnlyAtEnd" THEN s'=Restart
    ELSE LET amount == IF Fault="UnboundedUnit" THEN 3 ELSE Budget
             last == IF s.next+amount-1>3 THEN 3 ELSE s.next+amount-1
         IN s'=[s EXCEPT !.observed=[i \in Slots |->
             IF i \in s.next..last THEN s.current[i] ELSE s.observed[i]],
             !.next=last+1, !.spent=last-s.next+1, !.progress=@+1,
             !.unsafeRead=@ \/ ~(s.pub=s.cutPub /\ s.authority=s.cutAuthority /\ s.backing=s.cutBacking),
             !.pinned=IF Fault="DropPin" THEN FALSE ELSE @]
Handoff == /\ s.phase="Scan" /\ s.next=4
 /\ IF ~Matches THEN s'=Restart
    ELSE s'=[s EXCEPT !.phase="Install", !.open=Fault="HandoffGap",
      !.staleApplied=(s.observed#s.current \/ s.authority#s.cutAuthority \/ s.backing#s.cutBacking), !.spent=0]
Install == /\ s.phase="Install"
 /\ s'=[s EXCEPT !.phase="Seal", !.staleApplied=@ \/ s.observed#s.current]
Seal == /\ s.phase="Seal"
 /\ s'=[s EXCEPT !.phase="Retire", !.sealed=TRUE]
Retire == /\ s.phase="Retire"
 /\ s'=[s EXCEPT !.phase="Done", !.retired=TRUE]
Crash == /\ ~s.crash /\ s.phase \in {"Scan","Install","Seal","Retire"}
 /\ s'=[s EXCEPT !.phase="Recovery", !.observed=Blank, !.crash=TRUE,
       !.open=FALSE]
Recover == /\ s.phase="Recovery"
 /\ s'=[s EXCEPT !.phase=IF s.sealed THEN "Done" ELSE "Start",
       !.retired=s.sealed, !.fallback=TRUE]
Next == Start \/ Commit \/ Authority \/ Backing \/ Scan \/ Handoff \/ Install \/ Seal \/ Retire \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
NoStaleInstall == ~s.staleApplied
BoundedUnit == s.spent<=Budget
PinUntilSeal == ~s.sealed => s.pinned
ExclusiveTail == s.phase \in {"Install","Seal","Retire"} => ~s.open
SealBeforeRetire == s.retired => s.sealed
(* Revisions must be checked BEFORE using a stored physical cursor, even if
   eventual handoff would reject the stale result. *)
NoStaleCursorRead == ~s.unsafeRead
Witness == CASE Goal="Complete" -> s.phase="Done" /\ ~s.crash
 [] Goal="Overlap" -> s.phase="Done" /\ s.overlap /\ ~s.crash
 [] Goal="Fallback" -> s.phase="Done" /\ s.fallback /\ ~s.crash
 [] Goal="CrashResume" -> s.phase="Done" /\ s.crash /\ s.sealed
 [] OTHER -> FALSE
NotWitness == ~Witness
===============================================================
