---- MODULE PanicCleanup ----
EXTENDS Naturals, FiniteSets
CONSTANTS Old, Entry, Fault, Witness
Ids == {1,2,3}
VARIABLES phase, open, active, snapshots, protected, globalHold, aborted, exitActive, exitOpen, buffer, vmEntered
vars == <<phase,open,active,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Init == /\ phase="run" /\ open=Old /\ snapshots=Old /\ active=Entry
 /\ protected={} /\ globalHold=FALSE /\ aborted={} /\ exitActive=0 /\ exitOpen={}
 /\ buffer=TRUE /\ vmEntered=TRUE
CompleteBeforePanic == /\ phase="run" /\ active#0 /\ active\notin protected /\ ~globalHold
 /\ open'=open\ {active} /\ snapshots'=snapshots\ {active} /\ active'=0
 /\ UNCHANGED <<phase,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Create == \E id \in Ids\ open:
 /\ phase="run" /\ open'=open\cup{id} /\ snapshots'=snapshots\cup{id} /\ active'=id
 /\ UNCHANGED <<phase,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Switch == \E id \in open:
 /\ phase="run" /\ active'=id
 /\ UNCHANGED <<phase,open,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Protect == /\ phase="run" /\ active#0 /\ protected'=protected\cup{active}
 /\ UNCHANGED <<phase,open,active,snapshots,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Hold == /\ phase="run" /\ globalHold'=TRUE
 /\ UNCHANGED <<phase,open,active,snapshots,protected,aborted,exitActive,exitOpen,buffer,vmEntered>>
Panic == /\ phase="run" /\ phase'="cleanup" /\ exitActive'=active /\ exitOpen'=open
 /\ vmEntered'=FALSE /\ buffer'=FALSE
 /\ UNCHANGED <<open,active,snapshots,protected,globalHold,aborted>>
Eligible == IF globalHold THEN {} ELSE (open\ Old)\ protected
Clean == \E id \in (IF Fault="abortcaller" THEN open\ protected ELSE IF Fault="abortterminal" THEN open\ Old ELSE Eligible):
 /\ phase="cleanup" /\ Fault#"skipcleanup" /\ ~globalHold
 /\ open'=open\ {id} /\ snapshots'=snapshots\ {id} /\ aborted'=aborted\cup{id}
 /\ active'=(IF active=id THEN 0 ELSE active)
 /\ UNCHANGED <<phase,protected,globalHold,exitActive,exitOpen,buffer,vmEntered>>
Finish == /\ phase="cleanup" /\ (Eligible={} \/ Fault="skipcleanup") /\ phase'="done"
 /\ active'=(IF globalHold THEN active ELSE IF active\in protected /\ Fault#"restoreterminal" THEN active ELSE IF Entry\in open \/ Fault="resurrect" THEN Entry ELSE 0)
 /\ UNCHANGED <<open,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered>>
Next == CompleteBeforePanic \/ Create \/ Switch \/ Protect \/ Hold \/ Panic \/ Clean \/ Finish
Spec == Init /\ [][Next]_vars
CallerPreserved == (phase#"run" => (Old\cap exitOpen)\subseteq open) /\ aborted\cap Old={}
AuthorityPreserved == protected\subseteq open /\ (globalHold /\ phase="done" => open=exitOpen /\ active=exitActive)
OrdinaryGone == phase="done" /\ ~globalHold => (open\ Old)\ protected={}
SnapshotsMatch == snapshots=open
NoResurrection == active=0 \/ active\in open
ProtectedActive == phase="done" /\ exitActive\in protected => active=exitActive
RootsUnwound == phase#"run" => ~buffer /\ ~vmEntered
RestoredCaller == phase="done" /\ ~globalHold /\ exitActive\notin protected => active=(IF Entry\in open THEN Entry ELSE 0)
NotWitness == ~((Witness="reclaimed" /\ phase="done" /\ open={} /\ aborted#{}) \/
 (Witness="nested" /\ phase="done" /\ active=Entry /\ aborted#{} /\ Old#{}) \/
 (Witness="protected" /\ phase="done" /\ protected#{} /\ aborted={}))
====
