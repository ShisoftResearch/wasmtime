---------------------- MODULE CertificateLifecycle ----------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Fault, Fixture, MaxRecoveries
Workers == {"a","b"}
Records == 1..5
Node(w) == IF w = "a" THEN 3 ELSE 4
Zero == [n \in Records |-> 0]
Unknown == [epoch |-> 0, rank |-> 0, generation |-> 0]
Cert(e,r) == [epoch |-> e, rank |-> r, generation |-> 1]
AsSet(q) == {q[i] : i \in 1..Len(q)}
Reverse(q) == [i \in 1..Len(q) |-> q[Len(q)-i+1]]
Index(q,n) == CHOOSE i \in 1..Len(q) : q[i] = n
RECURSIVE Back(_,_,_)
Back(pred,n,k) == IF n = 0 \/ k = 0 THEN <<>> ELSE <<n>> \o Back(pred,pred[n],k-1)
VARIABLE s
vars == <<s>>
InitialMembers == IF Fixture = "linear" THEN {1,2} ELSE {1,2,3,4}
InitialPred == [n \in Records |-> CASE n = 1 -> 0 [] n = 2 -> 1 [] n = 5 -> 1
                      [] n = 3 -> 2 [] OTHER -> IF Fixture = "disconnected" THEN 0 ELSE 2]
Init == s = [mode |-> "auth", epoch |-> 1, present |-> InitialMembers \cup {5},
    authoritative |-> InitialMembers, pred |-> InitialPred, generation |-> [n \in Records |-> 1],
    proof |-> [n \in Records |-> Unknown], fwd |-> Zero, linked |-> {}, linkedTip |-> 2,
    tailOrdinal |-> 0, issued |-> {}, gate |-> "none", recovered |-> 0,
    phase |-> [w \in Workers |-> "new"], cursor |-> [w \in Workers |-> 0],
    observed |-> [w \in Workers |-> 0], observedRank |-> [w \in Workers |-> 0],
    reserved |-> [w \in Workers |-> 0], outcome |-> [n \in Records |-> IF n \in {1,2,5} THEN "committed" ELSE "absent"],
    scan |-> <<>>, scanAt |-> IF Fixture = "linear" THEN 2 ELSE 3,
    scanTip |-> IF Fixture = "linear" THEN 2 ELSE 3,
    rejectedTopology |-> FALSE, rejectedStale |-> FALSE, bothObserved |-> FALSE,
    provisional |-> FALSE, failedPartial |-> FALSE, recoveredPartial |-> FALSE, failedRegistered |-> FALSE, recoveredRegistered |-> FALSE]
Running == s.mode = "run"
Current(n) == n \in s.present /\ s.proof[n].epoch = s.epoch
              /\ s.proof[n].rank > 0 /\ s.proof[n].generation = s.generation[n]
ForwardOK(a,b) == Current(a) /\ Current(b) /\ s.proof[b].rank > s.proof[a].rank
BackwardOK(a,b) == Current(a) /\ Current(b) /\ s.proof[b].rank < s.proof[a].rank
Path(n) == Reverse(Back(s.pred,n,5))
BasicTopology(q) == /\ Len(q) > 0 /\ q[1] = 1 /\ q[Len(q)] = s.scanTip
    /\ Cardinality(AsSet(q)) = Len(q) /\ AsSet(q) \subseteq s.present
    /\ \A i \in 1..Len(q) : s.generation[q[i]] = 1
        /\ s.pred[q[i]] = IF i = 1 THEN 0 ELSE q[i-1]
FullTopology(q) == BasicTopology(q) /\ AsSet(q) = s.authoritative
AuthStep == /\ s.mode = "auth" /\ s.scanAt # 0
    /\ s.scanAt \in s.present /\ s.scanAt \notin AsSet(s.scan)
    /\ s' = [s EXCEPT !.scan = Append(@,s.scanAt), !.scanAt = s.pred[s.scanAt]]
AuthPublish == /\ s.mode = "auth" /\ s.scanAt = 0
    /\ LET q == Reverse(s.scan) IN
       /\ BasicTopology(q) /\ (Fault = "OmitCoverage" \/ AsSet(q) = s.authoritative)
       /\ s' = [s EXCEPT !.mode = "run", !.rejectedTopology = FALSE, !.linked = AsSet(q), !.linkedTip = s.scanTip,
           !.tailOrdinal = Len(q),
           !.proof = [n \in Records |-> IF n \in AsSet(q) THEN Cert(s.epoch,Index(q,n)) ELSE Unknown],
           !.fwd = [n \in Records |-> IF n \notin AsSet(q) \/ n = s.scanTip THEN 0 ELSE q[Index(q,n)+1]],
           !.issued = @ \cup {[epoch |-> s.epoch, node |-> q[i], rank |-> i] : i \in 1..Len(q)},
           !.recoveredPartial = @ \/ (s.recovered > 0 /\ s.failedPartial),
           !.recoveredRegistered = @ \/ (s.recovered > 0 /\ s.failedRegistered)]
AuthReject == /\ s.mode = "auth" /\ s.scanAt = 0 /\ ~FullTopology(Reverse(s.scan))
    /\ s' = [s EXCEPT !.mode = "quarantine", !.rejectedTopology = TRUE]
ObserveStart(w) == /\ Running /\ s.phase[w] = "new" /\ Node(w) \notin s.present
    /\ s' = [s EXCEPT !.cursor[w] = 1, !.phase[w] = "walk"]
ObserveStep(w) == /\ Running /\ s.phase[w] = "walk" /\ s.fwd[s.cursor[w]] # 0
    /\ ForwardOK(s.cursor[w],s.fwd[s.cursor[w]])
    /\ s' = [s EXCEPT !.cursor[w] = s.fwd[s.cursor[w]]]
ObserveTail(w) == /\ Running /\ s.phase[w] = "walk" /\ s.fwd[s.cursor[w]] = 0
    /\ Current(s.cursor[w])
    /\ s' = [s EXCEPT !.observed[w] = s.cursor[w], !.observedRank[w] = s.proof[s.cursor[w]].rank,
        !.phase[w] = "observed", !.bothObserved = @ \/
            (\E v \in Workers \ {w} : s.phase[v] = "observed" /\ s.observed[v] = s.cursor[w])]
Acquire(w) == /\ Running /\ s.gate = "none" /\ s.phase[w] = "observed"
    /\ s' = [s EXCEPT !.gate = w, !.phase[w] = "locked"]
(* No linkedTip/tail-address oracle in admission: the physical predecessor was
   obtained from raw forward cells, and its proof is compared to independent
   scalar tailOrdinal while holding the publication gate. *)
Reserve(w) == /\ Running /\ s.gate = w /\ s.phase[w] = "locked"
    /\ Current(s.observed[w]) /\ s.observedRank[w] = s.proof[s.observed[w]].rank
    /\ s.proof[s.observed[w]].rank = s.tailOrdinal /\ s.fwd[s.observed[w]] = 0
    /\ s' = [s EXCEPT !.reserved[w] = s.tailOrdinal+1, !.tailOrdinal = @ + 1,
        !.issued = @ \cup {[epoch |-> s.epoch, node |-> Node(w), rank |-> s.tailOrdinal+1]},
        !.pred[Node(w)] = s.observed[w], !.present = @ \cup {Node(w)},
        !.outcome[Node(w)] = "prepared", !.phase[w] = "reserved"]
RejectObserved(w) == /\ Running /\ s.gate = w /\ s.phase[w] = "locked"
    /\ (~Current(s.observed[w]) \/ s.proof[s.observed[w]].rank # s.tailOrdinal
        \/ s.fwd[s.observed[w]] # 0)
    /\ s' = [s EXCEPT !.phase[w] = "new", !.gate = "none", !.rejectedStale = TRUE]
Register(w) == /\ Running /\ s.gate = w /\ s.phase[w] = "reserved"
    /\ Current(s.observed[w]) /\ s.reserved[w] = s.proof[s.observed[w]].rank+1
    /\ s' = [s EXCEPT !.proof[Node(w)] = Cert(s.epoch,s.reserved[w]),
        !.authoritative = @ \cup {Node(w)}, !.phase[w] = "registered", !.provisional = TRUE]
Install(w) == /\ Running /\ s.gate = w /\ s.phase[w] = "registered"
    /\ s.fwd[s.observed[w]] = 0 /\ ForwardOK(s.observed[w],Node(w))
    /\ s' = [s EXCEPT !.fwd[s.observed[w]] = Node(w), !.linked = @ \cup {Node(w)},
        !.linkedTip = Node(w), !.phase[w] = "installed", !.outcome[Node(w)] = "pending"]
Release(w) == /\ Running /\ s.gate = w /\ s.phase[w] = "installed"
    /\ s.fwd[s.observed[w]] = Node(w) /\ ForwardOK(s.observed[w],Node(w))
    /\ s' = [s EXCEPT !.gate = "none", !.phase[w] = "done"]
Outcome(n,o) == /\ Running /\ s.outcome[n] = "pending"
    /\ s' = [s EXCEPT !.outcome[n] = o]
Fail(w) == /\ Running /\ s.gate = w /\ s.phase[w] \in {"locked","reserved","registered","installed"}
    /\ s' = [s EXCEPT !.mode = "quarantine", !.failedPartial = @ \/ s.phase[w] # "locked",
        !.failedRegistered = @ \/ s.phase[w] = "registered"]
RecoveryStart(tip) == /\ s.mode \in {"run","quarantine"} /\ s.recovered < MaxRecoveries
    /\ tip \in s.authoritative
    /\ s' = [s EXCEPT !.mode = "auth", !.epoch = @ + 1, !.recovered = @ + 1,
        !.scan = <<>>, !.scanAt = tip, !.scanTip = tip, !.proof = [n \in Records |-> Unknown],
        !.fwd = Zero, !.gate = "none", !.phase = [w \in Workers |-> "new"],
        !.outcome = [n \in Records |-> IF s.outcome[n] \in {"pending","prepared"}
                                      THEN "aborted" ELSE s.outcome[n]]]
BadPartialRelease(w) == /\ Running /\ Fault = "ReleasePartial" /\ s.gate = w
    /\ s.phase[w] \in {"reserved","registered"}
    /\ s' = [s EXCEPT !.gate = "none", !.phase[w] = "done"]
BadEdgeBeforeProof(w) == /\ Running /\ Fault = "EdgeBeforeProof" /\ s.gate = w
    /\ s.phase[w] = "reserved"
    /\ s' = [s EXCEPT !.fwd[s.observed[w]] = Node(w)]
Next == AuthStep \/ AuthPublish \/ AuthReject
    \/ (\E w \in Workers : ObserveStart(w) \/ ObserveStep(w) \/ ObserveTail(w)
        \/ Acquire(w) \/ Reserve(w) \/ RejectObserved(w) \/ Register(w) \/ Install(w)
        \/ Release(w) \/ Fail(w) \/ BadPartialRelease(w) \/ BadEdgeBeforeProof(w))
    \/ (\E n \in {3,4}, o \in {"committed","aborted"} : Outcome(n,o))
    \/ (\E tip \in Records : RecoveryStart(tip))
Spec == Init /\ [][Next]_vars
ProofsCurrent == {n \in Records : s.proof[n].epoch = s.epoch /\ s.proof[n].rank > 0}
UniqueIssuedRank == \A a,b \in s.issued : (a.epoch = b.epoch /\ a.rank = b.rank) => a.node = b.node
ProofCoversAuthoritative == s.mode \in {"run","quarantine"} /\ ~s.rejectedTopology =>
    ProofsCurrent = s.authoritative
ProofDescendant == s.mode \in {"run","quarantine"} /\ ~s.rejectedTopology =>
    \A n \in ProofsCurrent : /\ AsSet(Path(n)) \subseteq s.authoritative
        /\ Cardinality(AsSet(Path(n))) = Len(Path(n))
        /\ s.proof[n].rank = Len(Path(n))
        /\ \A i \in 1..Len(Path(n)) : s.proof[Path(n)[i]].rank = i
EdgeBeforeProofForbidden == s.mode \in {"run","quarantine"} =>
    \A n \in Records : s.fwd[n] # 0 => ForwardOK(n,s.fwd[n])
GateHandoffOnlyLinked == Running /\ s.gate = "none" =>
    /\ s.authoritative = s.linked /\ s.tailOrdinal = s.proof[s.linkedTip].rank
    /\ \A w \in Workers : s.phase[w] \notin {"reserved","registered","installed"}
NoRankOnDetachedE == s.proof[5].rank = 0
QuarantineBlocksAdmission == s.mode = "quarantine" =>
    \A w \in Workers : s.phase[w] # "locked" \/ s.gate = w
NoSharedObservedWitness == ~s.bothObserved
NoStaleRejectWitness == ~s.rejectedStale
NoProvisionalWitness == ~s.provisional
NoInstalledWitness == ~(Running /\ Cardinality(s.linked) = 4 /\ s.gate = "none")
NoQuarantineWitness == ~(s.mode = "quarantine" /\ s.failedPartial)
NoRecoveredPartialWitness == ~s.recoveredPartial
NoRecoveredRegisteredWitness == ~s.recoveredRegistered
NoRejectedTopologyWitness == ~s.rejectedTopology
=============================================================================
