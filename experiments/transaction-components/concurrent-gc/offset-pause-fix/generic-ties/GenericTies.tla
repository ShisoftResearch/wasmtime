-------------------------- MODULE GenericTies --------------------------
EXTENDS Integers, FiniteSets, Sequences
CONSTANTS Fault, Scenario, Goal
VARIABLE s
vars == <<s>>
Keys == 1..2
Versions == 1..2
Regions == 0..2
Slots == 1..3
Pairs == Keys \X Versions
EmptyWinner == [k \in Keys |-> 0]
EmptyGroups == [p \in Pairs |-> {}]
Candidate(k,v,r) == [key |-> k, version |-> v, region |-> r,
                     block |-> 1, offset |-> 0]
Candidates == {Candidate(k,v,r): k \in Keys, v \in Versions, r \in Regions}
Rebased(c) == <<4*c.region+c.block, c.offset>>
Address(c) == IF Fault="DropRebase" THEN <<c.block,c.offset>> ELSE Rebased(c)
Hidden == <<Candidate(1,1,0),Candidate(1,1,1),Candidate(1,2,2)>>
Same == <<Candidate(1,1,0),Candidate(1,1,0),Candidate(1,2,2)>>
Separate == <<Candidate(1,1,0),Candidate(2,1,1),Candidate(1,2,2)>>
(* Inputs are regional LATEST candidates, not raw regional histories. Repeated
   identical input is allowed to exercise idempotence. The regional reducer
   and checked native address rebasing are external prerequisites. *)
RegionalLatest(d) == \A i,j \in Slots:
  (d[i].region=d[j].region /\ d[i].key=d[j].key) => d[i]=d[j]
Domain == CASE Scenario="Hidden" -> {Hidden}
 [] Scenario="Same" -> {Same}
 [] Scenario="Separate" -> {Separate}
 [] OTHER -> {d \in [Slots -> Candidates]: RegionalLatest(d)}
Conflict(d) == \E i,j \in Slots:
 d[i].key=d[j].key /\ d[i].version=d[j].version /\ Rebased(d[i])#Rebased(d[j])
MaxVersion(d,k) == CHOOSE v \in 0..2:
  (v=0 \/ \E i \in Slots: d[i].key=k /\ d[i].version=v)
  /\ \A i \in Slots: d[i].key=k => d[i].version<=v
LatestConflict(d) == \E i,j \in Slots:
 d[i].key=d[j].key /\ d[i].version=d[j].version
 /\ d[i].version=MaxVersion(d,d[i].key) /\ Rebased(d[i])#Rebased(d[j])
Init == \E d \in Domain:
 s=[data |-> d, remaining |-> Slots, groups |-> EmptyGroups,
    rejected |-> FALSE, oldRejected |-> FALSE, oldWinner |-> EmptyWinner,
    winner |-> EmptyWinner, phase |-> "Join", order |-> <<>>]
Join == /\ s.phase="Join" /\ s.remaining#{}
 /\ \E i \in s.remaining:
   LET c == s.data[i]
       pair == <<c.key,c.version>>
       prior == s.groups[pair]
       old == s.oldWinner[c.key]
       oldEqual == IF old=0 THEN FALSE ELSE s.data[old].version=c.version
       oldHigher == IF old=0 THEN FALSE ELSE s.data[old].version>c.version
       oldConflict == IF old=0 THEN FALSE ELSE oldEqual /\ Rebased(s.data[old])#Rebased(c)
       conflict == CASE Fault="LatestOnly" -> FALSE
        [] Fault="SkipTieCheck" -> FALSE
        [] Fault="RejectSame" -> prior#{}
        [] Fault="IgnoreVersion" -> \E p \in Pairs: p[1]=c.key /\ s.groups[p]#{} /\ s.groups[p]#{Address(c)}
        [] OTHER -> prior#{} /\ prior#{Address(c)}
   IN s'=[s EXCEPT !.remaining=@\{i}, !.order=Append(@,i),
        !.groups[pair]=@ \cup {Address(c)}, !.rejected=@ \/ conflict,
        !.oldRejected=@ \/ oldConflict,
        !.oldWinner[c.key]=IF oldHigher \/ oldEqual THEN old ELSE i]
FinishJoin == /\ s.phase="Join" /\ s.remaining={}
 /\ s'=[s EXCEPT !.phase="Done",
      !.rejected=IF Fault="LatestOnly" THEN LatestConflict(s.data) ELSE @,
      !.winner=IF (IF Fault="LatestOnly" THEN LatestConflict(s.data) ELSE s.rejected)
        THEN EmptyWinner ELSE [k \in Keys |-> MaxVersion(s.data,k)]]
Next == Join \/ FinishJoin
Spec == Init /\ [][Next]_vars
NoMissedConflict == s.phase="Done" => (Conflict(s.data) => s.rejected)
NoFalseRejection == s.phase="Done" => (s.rejected => Conflict(s.data))
NeverWeakensOld == s.phase="Done" => (s.oldRejected => s.rejected)
CorrectWinner == (s.phase="Done" /\ ~s.rejected) =>
 s.winner=[k \in Keys |-> MaxVersion(s.data,k)]
(* Both rejection and successful result are functions of the input multiset,
   independent of every nondeterministically enumerated input permutation. *)
PermutationIndependent == s.phase="Done" =>
 (s.rejected=Conflict(s.data) /\
  s.winner=(IF Conflict(s.data) THEN EmptyWinner ELSE [k \in Keys |-> MaxVersion(s.data,k)]))
Witness == s.phase="Done" /\ CASE
 Goal="OldAcceptNewReject" -> ~s.oldRejected /\ s.rejected
 [] Goal="OldRejectNewReject" -> s.oldRejected /\ s.rejected
 [] Goal="SameOriginAccepted" -> ~s.rejected /\ ~s.oldRejected
 [] Goal="SeparateKeysAccepted" -> ~s.rejected /\ s.winner[1]=2 /\ s.winner[2]=1
 [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
