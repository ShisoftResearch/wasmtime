---- MODULE PanicCleanup ----
EXTENDS Naturals, FiniteSets
CONSTANTS Old, Entry, EntryTls, Fault, Witness
Ids == {1,2,3}
VARIABLES phase, open, active, snapshots, protected, globalHold, aborted, exitActive, exitOpen, buffer, vmEntered, tls, poisoned, badObserver
vars == <<phase,open,active,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,tls,poisoned,badObserver>>
Init == /\ phase="run" /\ open=Old /\ snapshots=Old /\ active=Entry
 /\ protected={} /\ globalHold=FALSE /\ aborted={} /\ exitActive=0 /\ exitOpen={}
 /\ buffer=TRUE /\ vmEntered=TRUE /\ tls=EntryTls /\ poisoned=FALSE /\ badObserver=FALSE
CompleteBeforePanic == /\ phase="run" /\ active#0 /\ active\notin protected /\ ~globalHold
 /\ open'=open\ {active} /\ snapshots'=snapshots\ {active} /\ active'=0 /\ tls'=0
 /\ UNCHANGED <<phase,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,poisoned,badObserver>>
Create == \E id \in Ids\ open:
 /\ phase="run" /\ open'=open\cup{id} /\ snapshots'=snapshots\cup{id} /\ active'=id /\ tls'=id
 /\ UNCHANGED <<phase,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,poisoned,badObserver>>
Switch == \E id \in open:
 /\ phase="run" /\ active'=id /\ tls'=id
 /\ UNCHANGED <<phase,open,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,poisoned,badObserver>>
Protect == /\ phase="run" /\ active#0 /\ protected'=protected\cup{active}
 /\ UNCHANGED <<phase,open,active,snapshots,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,tls,poisoned,badObserver>>
Hold == /\ phase="run" /\ globalHold'=TRUE
 /\ UNCHANGED <<phase,open,active,snapshots,protected,aborted,exitActive,exitOpen,buffer,vmEntered,tls,poisoned,badObserver>>
Panic == /\ phase="run" /\ phase'="cleanup" /\ exitActive'=active /\ exitOpen'=open
 /\ vmEntered'=FALSE
 /\ UNCHANGED <<open,active,snapshots,protected,globalHold,aborted,tls,poisoned,buffer,badObserver>>
Eligible == IF globalHold THEN {} ELSE (open\ Old)\ protected
Clean == \E id \in (IF Fault="abortcaller" THEN open\ protected ELSE IF Fault="abortterminal" THEN open\ Old ELSE Eligible):
 /\ phase="cleanup" /\ Fault#"skipcleanup" /\ ~globalHold
 /\ open'=open\ {id} /\ snapshots'=snapshots\ {id} /\ aborted'=aborted\cup{id}
 /\ active'=(IF active=id THEN 0 ELSE active) /\ tls'=(IF active=id THEN 0 ELSE tls)
 /\ UNCHANGED <<phase,protected,globalHold,exitActive,exitOpen,buffer,vmEntered,poisoned,badObserver>>
Finish == /\ phase="cleanup" /\ (Eligible={} \/ Fault="skipcleanup") /\ phase'="rootsdrop"
 /\ active'=(IF globalHold THEN active ELSE IF active\in protected /\ Fault#"restoreterminal" THEN active ELSE IF Entry\in open \/ Fault="resurrect" THEN Entry ELSE 0)
 /\ tls'=(IF globalHold \/ active\in protected THEN tls ELSE IF Fault="droptls" THEN 0
          ELSE IF Entry#0 /\ Entry\notin open /\ EntryTls=Entry THEN 0 ELSE EntryTls)
 /\ UNCHANGED <<open,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,poisoned,badObserver>>
CleanupFailure == /\ phase="cleanup" /\ phase'="rootsdrop" /\ poisoned'=TRUE
 /\ globalHold'=(Fault#"ignoreerror")
 /\ UNCHANGED <<open,active,snapshots,protected,aborted,exitActive,exitOpen,buffer,vmEntered,tls,badObserver>>
DropBuffer == /\ phase="rootsdrop" /\ phase'="done" /\ buffer'=FALSE
 /\ UNCHANGED <<open,active,snapshots,protected,globalHold,aborted,exitActive,exitOpen,vmEntered,tls,poisoned,badObserver>>
ObserveDuringCleanup == /\ phase\in {"cleanup","rootsdrop"} /\ buffer /\ Fault="observebuffer"
 /\ badObserver'=TRUE
 /\ UNCHANGED <<phase,open,active,snapshots,protected,globalHold,aborted,exitActive,exitOpen,buffer,vmEntered,tls,poisoned>>
Next == DropBuffer \/ ObserveDuringCleanup \/ CleanupFailure \/ CompleteBeforePanic \/ Create \/ Switch \/ Protect \/ Hold \/ Panic \/ Clean \/ Finish
Spec == Init /\ [][Next]_vars
CallerPreserved == (phase#"run" => (Old\cap exitOpen)\subseteq open) /\ aborted\cap Old={}
AuthorityPreserved == protected\subseteq open /\ (globalHold /\ ~poisoned /\ phase="done" => open=exitOpen /\ active=exitActive)
OrdinaryGone == phase="done" /\ ~globalHold => (open\ Old)\ protected={}
SnapshotsMatch == snapshots=open
NoResurrection == active=0 \/ active\in open
ProtectedActive == phase="done" /\ exitActive\in protected => active=exitActive
ErrorClosed == poisoned => globalHold
TlsRestored == phase="done" /\ ~globalHold /\ exitActive\notin protected =>
 tls=(IF Entry#0 /\ Entry\notin open /\ EntryTls=Entry THEN 0 ELSE EntryTls)
RootsUnwound == (phase="done" => ~buffer) /\ (phase#"run" => ~vmEntered)
NoStaleRootObservation == ~badObserver
RestoredCaller == phase="done" /\ ~globalHold /\ exitActive\notin protected => active=(IF Entry\in open THEN Entry ELSE 0)
NotWitness == ~((Witness="reclaimed" /\ phase="done" /\ open={} /\ aborted#{}) \/
 (Witness="nested" /\ phase="done" /\ active=Entry /\ aborted#{} /\ Old#{}) \/
 (Witness="protected" /\ phase="done" /\ protected#{} /\ aborted={}) \/ (Witness="poison" /\ poisoned /\ globalHold))
====
