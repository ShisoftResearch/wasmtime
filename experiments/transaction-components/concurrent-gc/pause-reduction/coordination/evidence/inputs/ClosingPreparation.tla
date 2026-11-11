---------------------- MODULE ClosingPreparation ----------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, Goal
VARIABLE s
vars == <<s>>
Objects == {1,2,3}
E == [o \in Objects |-> IF o=3 THEN 0 ELSE 1]
EMarks == {1}
Keep(v) == EMarks \cup {o \in Objects : v[o]#E[o]}
Fresh == s.cut=s.commits /\ s.base=s.authority /\ s.cohort=s.backing
         /\ s.frozen=s.truth
Matches == (s.cut=s.commits \/ Fault \in {"IgnoreCommit","InstallStale"})
           /\ (s.base=s.authority \/ Fault="IgnoreAuthority")
           /\ (s.cohort=s.backing \/ Fault="IgnoreBacking")
           /\ (s.frozen=s.truth \/ Fault \in {"IgnoreCommit","InstallStale"})
Init == s=[phase |-> "Capture", open |-> FALSE, fallback |-> FALSE,
           truth |-> E, ram |-> E, commits |-> 0, authority |-> 0, backing |-> 0,
           frozen |-> E, cut |-> 0, base |-> 0, cohort |-> 0,
           roots |-> {1}, rootChanged |-> FALSE, staged |-> 0, retries |-> 0,
           pin |-> TRUE, e |-> E, marks |-> EMarks, keep |-> {},
           durable |-> FALSE, freed |-> {}, tail |-> 0,
           overlap |-> FALSE, rejected |-> FALSE, staleApplied |-> FALSE]
Capture == /\ s.phase="Capture"
           /\ s'=[s EXCEPT !.phase="Prepare", !.frozen=s.truth,
                     !.cut=s.commits, !.base=s.authority, !.cohort=s.backing,
                     !.staged=0, !.open=~s.fallback]
Commit == /\ s.open /\ s.commits<2
          /\ \E o \in Objects :
             LET v==[s.truth EXCEPT ![o]=@+1] IN
             s'=[s EXCEPT !.truth=v, !.ram=v, !.commits=@+1,
                         !.overlap=@ \/ s.phase="Prepare"]
ChangeAuthority == /\ s.open /\ s.authority=0
                   /\ s'=[s EXCEPT !.authority=1]
ChangeBacking == /\ s.open /\ s.backing=0
                 /\ s'=[s EXCEPT !.backing=1]
(* A new host/volatile root without a publication is an overapproximation.
   Existing native root membership checking must reject it if unprotected. *)
HostRoot == /\ s.open /\ ~s.rootChanged
            /\ s'=[s EXCEPT !.roots={1,2}, !.rootChanged=TRUE]
Prepare == /\ s.phase="Prepare" /\ s.staged<2
           /\ s'=[s EXCEPT !.staged=@+1,
                     !.ram=IF Fault="EarlyInstall" THEN s.frozen ELSE @]
Handoff == /\ s.phase="Prepare" /\ s.staged=2
           /\ IF ~Matches THEN
                 s'=[s EXCEPT !.phase="Capture", !.open=FALSE,
                    !.retries=@+1, !.fallback=(s.retries>=1)]
              ELSE IF ~(s.roots \subseteq Keep(s.frozen)) /\ Fault#"IgnoreRoots" THEN
                 s'=[s EXCEPT !.phase="Rejected", !.open=FALSE, !.rejected=TRUE]
              ELSE s'=[s EXCEPT !.phase="Tail", !.open=Fault="Gap",
                    !.ram=IF Fault="InstallStale" THEN s.frozen ELSE @,
                    !.keep=Keep(s.frozen), !.staleApplied=~Fresh]
Tail == /\ s.phase="Tail" /\ s.tail<2
        /\ s'=[s EXCEPT !.tail=@+1]
Seal == /\ s.phase="Tail" /\ s.tail=2
        /\ s'=[s EXCEPT !.phase="Postmark", !.durable=TRUE,
                          !.open=Fault="OpenPostmark", !.pin=FALSE]
Retire == /\ s.phase="Postmark"
          /\ s'=[s EXCEPT !.phase="Done",
               !.freed={o \in Objects : s.truth[o]#0 /\ o \notin s.keep}]
EarlyRetire == /\ Fault="EarlyRetire" /\ s.phase="Prepare" /\ s.freed={}
               /\ s'=[s EXCEPT !.freed={2}]
Next == Capture \/ Commit \/ ChangeAuthority \/ ChangeBacking \/ HostRoot
        \/ Prepare \/ Handoff \/ Tail \/ Seal \/ Retire \/ EarlyRetire
Spec == Init /\ [][Next]_vars
EImmutable == s.e=E /\ s.marks=EMarks
CurrentPreserved == s.ram=s.truth
FreshApplication == ~s.staleApplied
RetirementFenced == s.phase \in {"Postmark","Done"} => ~s.open
NoEarlyRetire == s.freed={} \/ s.durable
FinalExact == s.durable => Fresh
RootCoverage == s.durable => s.roots \subseteq s.keep
ExtraChangesKept == s.durable => Keep(s.truth) \subseteq s.keep
SourceProtection == s.phase \in {"Capture","Prepare","Tail"} => s.pin
Witness == CASE Goal="Overlap" -> s.overlap /\ s.durable
             [] Goal="Retry" -> s.retries>0 /\ s.durable
             [] Goal="Fallback" -> s.fallback /\ s.durable
             [] Goal="HostReject" -> s.rejected /\ s.rootChanged
             [] Goal="NewAllocation" -> s.durable /\ s.truth[3]>0 /\ 3 \in s.keep
             [] Goal="TwoExtraChanges" -> s.durable /\ {2,3} \subseteq s.keep
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
