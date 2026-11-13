----------------------------- MODULE AtomicChain -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, Snapshot, Mode
Nodes == 0..5
Writers == 1..2
Hints == 1..2
Anc(p,n) == {p[n],p[p[n]],p[p[p[n]]],p[p[p[p[n]]]]}
VARIABLE s
vars == <<s>>
Init == s = [forward |-> [n \in Nodes |-> 0], pred |-> [n \in Nodes |-> 0],
    history |-> [n \in Nodes |-> 0], initialized |-> [n \in Nodes |-> n \in {0,1,5}],
    certified |-> [n \in Nodes |-> n=1], rank |-> [n \in Nodes |-> IF n=1 THEN 1 ELSE 0],
    released |-> [n \in Nodes |-> n=1], published |-> {1}, tailRank |-> 1,
    decision |-> [n \in Nodes |-> IF n=1 THEN "committed" ELSE "pending"],
    stage |-> [w \in Writers |-> "prepare"], source |-> [w \in Writers |-> 1],
    candidate |-> [w \in Writers |-> w+1], owner |-> 0,
    lp |-> {}, retried |-> FALSE, loaded |-> FALSE, hops |-> <<>>,
    quarantined |-> FALSE, usedQuarantine |-> FALSE, failedPrepared |-> FALSE,
    cursor |-> 1, next |-> 0, reader |-> "load", visible |-> TRUE,
    steps |-> 0, returned |-> FALSE, result |-> 0,
    hintExpected |-> [h \in Hints |-> 0], hintTarget |-> [h \in Hints |-> 0],
    captured |-> {}, shortened |-> {}, lostCAS |-> FALSE, rollback |-> FALSE]
Prepare(w) == /\ s.stage[w]="prepare"
    /\ LET n==s.candidate[w] IN
       s'=[s EXCEPT !.pred[n]=s.source[w], !.history[n]=s.source[w],
           !.initialized[n]=Fault#"PublishUninitialized", !.stage[w]="prepared"]
Acquire(w) == /\ s.owner=0 /\ s.stage[w]="prepared"
    /\ s'=[s EXCEPT !.owner=w]
(* A stale expected-null CAS is guaranteed to fail. No target certificate is
   issued for that candidate. Native code may refine this to revalidation. *)
FailedCAS(w) == /\ s.owner=w /\ s.stage[w]="prepared"
    /\ s.forward[s.source[w]]#0
    /\ s'=[s EXCEPT !.stage[w]="chase", !.retried=TRUE]
Chase(w) == /\ s.owner=w /\ s.stage[w]="chase" /\ s.forward[s.source[w]]#0
    /\ s'=[s EXCEPT !.source[w]=s.forward[s.source[w]]]
Reprepare(w) == /\ s.owner=w /\ s.stage[w]="chase" /\ s.forward[s.source[w]]=0
    /\ ~s.initialized[4]
    /\ s'=[s EXCEPT !.candidate[w]=4, !.pred[4]=s.source[w],
        !.history[4]=s.source[w], !.initialized[4]=TRUE, !.stage[w]="prepared"]
Register(w) == /\ s.owner=w /\ s.stage[w]="prepared"
    /\ s.forward[s.source[w]]=0 /\ s.rank[s.source[w]]=s.tailRank
    /\ s.pred[s.candidate[w]]=s.source[w]
    /\ LET n==s.candidate[w] IN
       s'=[s EXCEPT !.certified[n]=TRUE, !.rank[n]=s.tailRank+1,
           !.tailRank=@+1, !.stage[w]="registered"]
PublishCAS(w) == /\ s.owner=w /\ s.stage[w]="registered"
    /\ s.forward[s.source[w]]=0
    /\ LET n==s.candidate[w] IN
       s'=[s EXCEPT !.forward[s.source[w]]=n, !.published=@\cup{n},
           !.released[n]=Fault#"NoRelease", !.stage[w]="installed",
           !.pred[n]=IF Fault="DropBackward" THEN 0 ELSE @]
(* Before registration there is no issued rank to undo. After registration,
   an installation error leaves an unpublished certificate and closes live
   authority. Recovery, not rollback of a visible rank, establishes a new epoch. *)
FailPrepared(w) == /\ s.owner=w /\ s.stage[w]="prepared"
    /\ s'=[s EXCEPT !.stage[w]="finished", !.failedPrepared=TRUE,
        !.decision[s.candidate[w]]="aborted"]
FailRegistered(w) == /\ s.owner=w /\ s.stage[w]="registered"
    /\ s'=[s EXCEPT !.quarantined=TRUE, !.owner=0, !.stage[w]="failed"]
UseQuarantine == /\ s.quarantined /\ Fault="IgnoreQuarantine"
    /\ s'=[s EXCEPT !.usedQuarantine=TRUE]
PersistLP(w) == /\ s.owner=w /\ s.stage[w]="installed" /\ w\notin s.lp
    /\ s'=[s EXCEPT !.lp=@\cup{w}]
Commit(w) == /\ s.owner=w /\ s.stage[w]="installed" /\ w\in s.lp
    /\ s'=[s EXCEPT !.decision[s.candidate[w]]="committed", !.stage[w]="finished"]
Abort(w) == /\ s.owner=w /\ s.stage[w]="installed" /\ w\notin s.lp
    /\ s'=[s EXCEPT !.decision[s.candidate[w]]="aborted", !.stage[w]="finished"]
Release(w) == /\ s.owner=w /\ s.stage[w]="finished"
    /\ s'=[s EXCEPT !.owner=0]
LoadForward == /\ s.reader="load" /\ s.steps<4
    /\ IF s.forward[s.cursor]=0
       THEN s'=[s EXCEPT !.reader="back"]
       ELSE LET n==s.forward[s.cursor] IN
         s'=[s EXCEPT !.next=n, !.reader="authenticate", !.loaded=TRUE,
             !.visible=s.released[n] /\ Fault#"RelaxedAcquire"]
AuthenticateHop == /\ s.reader="authenticate"
    /\ s'=[s EXCEPT !.hops=Append(@,[valid |-> s.visible /\ s.initialized[s.next]
        /\ s.certified[s.next] /\ s.next\in s.published
        /\ s.cursor\in Anc(s.history,s.next)]), !.cursor=s.next,
        !.steps=@+1, !.reader="load"]
Eligible(n) == n#0 /\ s.decision[n]="committed" /\ (n=1 \/ Snapshot>=2)
SelectBack == /\ s.reader="back"
    /\ IF s.cursor=0 \/ Eligible(s.cursor)
       THEN s'=[s EXCEPT !.returned=TRUE, !.result=s.cursor, !.reader="done"]
       ELSE s'=[s EXCEPT !.cursor=s.pred[s.cursor]]
CaptureHint(h,n) == /\ h\notin s.captured /\ s.forward[1]#0
    /\ (n\in s.published\{1} \/ (Fault="SameIdFork" /\ n=5))
    /\ (n=5 \/ s.rank[n]>=s.rank[s.forward[1]])
    /\ s'=[s EXCEPT !.hintExpected[h]=s.forward[1], !.hintTarget[h]=n,
        !.captured=@\cup{h}]
Shorten(h) == /\ h\in s.captured\s.shortened
    /\ LET n==s.hintTarget[h]
           won==s.forward[1]=s.hintExpected[h] \/ Fault="ShortcutStore"
       IN s'=[s EXCEPT !.forward[1]=IF won THEN n ELSE @,
           !.shortened=@\cup{h}, !.lostCAS=@ \/ ~won,
           !.rollback=@ \/ (won /\ s.rank[n]<s.rank[s.forward[1]])]
NullShortcut == /\ Fault="ShortenNull" /\ s.forward[1]=0
    /\ s'=[s EXCEPT !.forward[1]=1]
LiveNext == (\E w\in Writers : Prepare(w) \/ Acquire(w) \/ FailedCAS(w) \/ Chase(w)
    \/ Reprepare(w) \/ Register(w) \/ PublishCAS(w) \/ PersistLP(w)
    \/ Commit(w) \/ Abort(w) \/ Release(w) \/ FailPrepared(w) \/ FailRegistered(w))
    \/ (Mode\in {"reader","combined"} /\ (LoadForward \/ AuthenticateHop \/ SelectBack))
    \/ (Mode\in {"shortening","combined"} /\ (\E h\in Hints,n\in 1..5 : CaptureHint(h,n)))
    \/ (Mode\in {"shortening","combined"} /\ (\E h\in Hints : Shorten(h))) \/ NullShortcut
Next == (~s.quarantined /\ LiveNext) \/ UseQuarantine
Spec == Init /\ [][Next]_vars
NoUseOfQuarantine == ~s.usedQuarantine
CertificatesCanonical == \A n\in Nodes : s.certified[n] =>
    n=1 \/ (s.initialized[n] /\ s.certified[s.pred[n]] /\
            s.rank[n]=s.rank[s.pred[n]]+1)
FullRankClosure == s.tailRank=Cardinality({n\in Nodes : s.certified[n]})
    /\ (\A a,b\in Nodes : (s.certified[a] /\ s.certified[b] /\ s.rank[a]=s.rank[b]) => a=b)
PublishedInitialized == \A n\in s.published : s.initialized[n]
ForwardCurrentDescendant == \A n\in s.published : s.forward[n]=0 \/
    (s.forward[n]\in s.published /\ n\in Anc(s.history,s.forward[n]))
ImmutableBackward == \A n\in s.published : s.pred[n]=s.history[n]
AcquireSeesPublication == \A i\in 1..Len(s.hops) : s.hops[i].valid
ShortcutMonotone == ~s.rollback
OldSnapshotPreserved == s.returned /\ Snapshot=1 => s.result=1
SelectedEligible == s.returned => s.result=0 \/ Eligible(s.result)
NoQuarantineWitness == ~s.quarantined
NoPreparedFailureWitness == ~s.failedPrepared
NoUnpublishedCertificateWitness == ~(s.quarantined /\ \E n\in Nodes : s.certified[n] /\ n\notin s.published)
NoAppendWitness == Cardinality(s.published)<3
NoRetryWitness == ~s.retried
NoAcquireWitness == ~s.loaded
NoAbortWitness == ~\E n\in s.published : s.decision[n]="aborted"
NoShortenRaceWitness == ~s.lostCAS
NoSnapshotWitness == ~s.returned
=============================================================================
