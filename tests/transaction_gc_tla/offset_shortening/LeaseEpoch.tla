---------------------------- MODULE LeaseEpoch ----------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Fault, Scenario, Direction
Records == 1..6
Roles == {"anchor","hop","next","tail"}
Zero == [n \in Records |-> 0]
EmptyHeld == [r \in Roles |-> 0]
Unknown == [epoch |-> 0, rank |-> 0, generation |-> 0]
Cert(e,r) == [epoch |-> e, rank |-> r, generation |-> 1]
AsSet(q) == {q[i] : i \in 1..Len(q)}
Reverse(q) == [i \in 1..Len(q) |-> q[Len(q)-i+1]]
Index(q,n) == CHOOSE i \in 1..Len(q) : q[i] = n
VARIABLE s
vars == <<s>>
Init == s = [mode |-> "auth", epoch |-> 1, baseline |-> 1,
    authoritative |-> {1,2,3,4}, e |-> {5}, pred |-> [n \in Records |-> CASE n=1 -> 0 [] n=2 -> 1 [] n=3 -> 2 [] n=4 -> 3 [] n=5 -> 1 [] OTHER -> 0],
    generation |-> [n \in Records |-> 1], proof |-> [n \in Records |-> Unknown],
    outcome |-> [n \in Records |-> IF n=3 THEN "pending" ELSE IF n=4 THEN "aborted" ELSE "committed"],
    fwd |-> Zero, scan |-> <<>>, scanAt |-> 4,
    phase |-> "idle", held |-> EmptyHeld, opEpoch |-> 0, anchor |-> 0,
    hop |-> 0, rawNext |-> 0, expected |-> 0, target |-> 0,
    sourceCert |-> Unknown, targetCert |-> Unknown, normalized |-> FALSE,
    switched |-> FALSE, writes |-> {}, reused |-> {}, rejectedStale |-> FALSE,
    backwardDone |-> FALSE, rejectedBadHop |-> FALSE, triedBadHop |-> FALSE, rejectedGeneration |-> FALSE]
Running == s.mode = "run"
LeaseCount(n) == Cardinality({r \in Roles : s.held[r] = n})
AllReleased == \A r \in Roles : s.held[r] = 0
Current(n) == n \in Records /\ s.proof[n].epoch = s.epoch
    /\ s.proof[n].rank > 0 /\ (Fault = "SkipGeneration" \/ s.proof[n].generation = s.generation[n])
HopOK(a,b) == /\ Current(a) /\ Current(b)
    /\ IF Direction = "forward" THEN s.proof[b].rank > s.proof[a].rank
       ELSE s.proof[b].rank < s.proof[a].rank
FullTopology(q) == /\ Len(q) > 0 /\ q[1] = s.baseline /\ q[Len(q)] = 4
    /\ AsSet(q) = s.authoritative /\ Cardinality(AsSet(q)) = Len(q)
    /\ \A i \in 1..Len(q) : s.generation[q[i]] = 1
        /\ (IF i = 1 THEN TRUE ELSE s.pred[q[i]] = q[i-1])
AuthStep == /\ s.mode = "auth" /\ s.scanAt # 0 /\ s.scanAt \notin AsSet(s.scan)
    /\ s' = [s EXCEPT !.scan = Append(@,s.scanAt),
        !.scanAt = IF s.scanAt = s.baseline THEN 0 ELSE s.pred[s.scanAt]]
AuthPublish == /\ s.mode = "auth" /\ s.scanAt = 0
    /\ LET q == Reverse(s.scan) IN
       /\ FullTopology(q)
       /\ s' = [s EXCEPT !.mode = "run",
           !.proof = [n \in Records |-> IF n \in AsSet(q) /\
                   ~(Fault = "DropSuffix" /\ s.epoch = 2 /\ n \in {3,4})
                  THEN Cert(s.epoch,Index(q,n)) ELSE Unknown],
           !.fwd = [n \in Records |-> IF n \notin AsSet(q) \/ n=4 THEN 0 ELSE q[Index(q,n)+1]]]
Start == /\ Running /\ s.phase = "idle"
    /\ LET a == IF Direction = "forward" THEN s.baseline ELSE 4 IN
       /\ Current(a)
       /\ s' = [s EXCEPT !.phase = "walk", !.anchor = a, !.hop = a,
           !.held = [EmptyHeld EXCEPT !["anchor"] = a, !["hop"] = a],
           !.opEpoch = s.epoch, !.sourceCert = s.proof[a]]
ReadRaw == /\ Running /\ s.phase = "walk"
    /\ (IF Direction = "forward" THEN s.fwd[s.hop] # 0 ELSE s.hop # s.baseline)
    /\ s' = [s EXCEPT !.rawNext = IF Direction = "forward" THEN s.fwd[s.hop] ELSE s.pred[s.hop],
        !.phase = "acquire", !.expected = IF s.hop = s.anchor
            THEN (IF Direction = "forward" THEN s.fwd[s.hop] ELSE s.pred[s.hop]) ELSE @]
(* The very first source -> expected hop uses exactly the same proof/generation
   check as every later hop. Address is obtained from the raw cell, never rank. *)
AcquireNext == /\ Running /\ s.phase = "acquire" /\ s.rawNext # 0
    /\ s.opEpoch = s.epoch /\ HopOK(s.hop,s.rawNext)
    /\ s' = [s EXCEPT !.held["next"] = IF Fault = "OmitTargetLease" THEN 0 ELSE s.rawNext,
        !.phase = "transfer"]
RejectInvalidHop == /\ Running /\ s.phase = "acquire" /\ s.rawNext # 0
    /\ ~HopOK(s.hop,s.rawNext)
    /\ s' = [s EXCEPT !.phase = "release",
        !.rejectedGeneration = @ \/ s.generation[s.rawNext] # 1]
DropOld == /\ Running /\ s.phase = "transfer"
    /\ s' = [s EXCEPT !.held["hop"] = 0, !.phase = "promote"]
Promote == /\ Running /\ s.phase = "promote"
    /\ s' = [s EXCEPT !.hop = s.rawNext, !.held["hop"] = s.rawNext,
        !.held["next"] = 0, !.phase = "walk"]
ObserveEnd == /\ Running /\ s.phase = "walk"
    /\ (IF Direction = "forward" THEN s.fwd[s.hop] = 0 ELSE s.hop = s.baseline)
    /\ Current(s.hop) /\ s.opEpoch = s.epoch
    /\ s' = [s EXCEPT !.target = s.hop, !.targetCert = s.proof[s.hop],
        !.held["tail"] = s.hop, !.held["hop"] = 0, !.phase = "cas"]
WriteRecord == [epoch |-> s.epoch, proofEpoch |-> s.opEpoch,
               currentRole |-> s.anchor \in s.authoritative /\ s.target \in s.authoritative]
CAS == /\ Running /\ Direction = "forward" /\ s.phase = "cas"
    /\ s.opEpoch = s.epoch /\ Current(s.anchor) /\ Current(s.target)
    /\ s.held["anchor"] = s.anchor /\ s.held["tail"] = s.target
    /\ s.expected # 0 /\ s.fwd[s.anchor] = s.expected /\ HopOK(s.anchor,s.target)
    /\ s' = [s EXCEPT !.fwd[s.anchor] = s.target, !.writes = @ \cup {WriteRecord}, !.phase = "release"]
CASMiss == /\ Running /\ Direction = "forward" /\ s.phase = "cas"
    /\ s.fwd[s.anchor] # s.expected
    /\ s' = [s EXCEPT !.phase = "release"]
BackwardEnd == /\ Running /\ Direction = "backward" /\ s.phase = "cas"
    /\ s.opEpoch = s.epoch /\ Current(s.anchor) /\ Current(s.target)
    /\ s' = [s EXCEPT !.phase = "release", !.backwardDone = TRUE]
Release == /\ Running /\ s.phase = "release"
    /\ s' = [s EXCEPT !.held = EmptyHeld, !.phase = "done"]
Normalize == /\ Running /\ ~s.normalized
    /\ s' = [s EXCEPT !.normalized = TRUE,
        !.fwd = [n \in Records |-> IF n \in s.authoritative /\ n # 4 THEN 4 ELSE 0]]
(* Selected baseline changes from physical 1 to physical 2. Uncovered physical
   suffix 3(pending),4(aborted) remains authoritative, independent of outcomes.
   No bodies or canonical predecessor fields are rewritten or reclaimed. *)
ReplaceEpoch == /\ Running /\ Scenario = "epoch" /\ ~s.switched
    /\ (Fault = "EpochWhileLeased" \/ (AllReleased /\ s.phase \in {"idle","done"}))
    /\ s' = [s EXCEPT !.epoch = 2, !.baseline = 2, !.authoritative = {2,3,4},
        !.e = {1,5}, !.mode = "auth", !.proof = [n \in Records |-> Unknown],
        !.scan = <<>>, !.scanAt = 4, !.fwd = Zero, !.switched = TRUE]
RetryStale == /\ Running /\ s.switched /\ s.phase = "done" /\ s.opEpoch = 1
    /\ s' = [s EXCEPT !.rejectedStale = ~Current(s.anchor) \/ s.opEpoch # s.epoch]
BadStaleWrite == /\ Running /\ Fault = "StaleEpoch" /\ s.switched
    /\ s.phase = "done" /\ s.opEpoch = 1 /\ s.target # 0
    /\ s.sourceCert.epoch = s.targetCert.epoch /\ s.sourceCert.rank < s.targetCert.rank
    /\ s' = [s EXCEPT !.fwd[s.anchor] = s.target, !.writes = @ \cup {WriteRecord}]
(* This lease-only retirement eligibility is an EXTERNAL assumption, unrelated
   to shortcut reachability. Epoch-replacement cases only reuse spare record 6.
   Lease cases additionally stress target 2 becoming eligible after Normalize;
   a stale raw pointer then must fail generation validation on acquisition. *)
Reuse(n) == /\ Running /\ n \in (IF Scenario = "lease" /\ s.normalized THEN {2,6} ELSE {6})
    /\ s.generation[n] = 1
    /\ (LeaseCount(n) = 0 \/ Fault = "IgnoreReuseLease")
    /\ s' = [s EXCEPT !.generation[n] = 2, !.reused = @ \cup {n}]
BadEarlyRelease == /\ Running /\ Fault = "EarlyReleaseOld" /\ s.phase = "acquire"
    /\ s.hop # s.anchor
    /\ s' = [s EXCEPT !.held["hop"] = 0]
BadAnchorRelease == /\ Running /\ Fault = "ReleaseAnchor" /\ s.phase = "cas"
    /\ s' = [s EXCEPT !.held["anchor"] = 0]
BadTailRelease == /\ Running /\ Fault = "ReleaseTail" /\ s.phase = "cas"
    /\ s' = [s EXCEPT !.held["tail"] = 0]
TryBadBackward == /\ Running /\ Direction = "backward" /\ ~s.triedBadHop
    /\ LET accepted == IF Fault = "BackwardRank" THEN Current(3) /\ Current(4)
                       ELSE HopOK(3,4) IN
       s' = [s EXCEPT !.triedBadHop = TRUE, !.rejectedBadHop = ~accepted,
           !.writes = IF accepted THEN @ \cup {[epoch |-> s.epoch, proofEpoch |-> 0, currentRole |-> FALSE]} ELSE @]
Next == AuthStep \/ AuthPublish \/ Start \/ ReadRaw \/ AcquireNext \/ RejectInvalidHop \/ DropOld \/ Promote
    \/ ObserveEnd \/ CAS \/ CASMiss \/ BackwardEnd \/ Release \/ Normalize
    \/ ReplaceEpoch \/ RetryStale \/ BadStaleWrite \/ (\E n \in Records : Reuse(n))
    \/ BadEarlyRelease \/ BadAnchorRelease \/ BadTailRelease \/ TryBadBackward
Spec == Init /\ [][Next]_vars
RequiredRefs == AsSet(<<s.held["anchor"],s.held["hop"],s.held["next"],s.held["tail"]>>) \ {0}
HeldAlive == \A n \in RequiredRefs : s.generation[n] = 1
OldHeldUntilTarget == s.phase \in {"walk","acquire","transfer"} => s.held["hop"] = s.hop
TargetBeforeOldRelease == s.phase \in {"transfer","promote"} => s.held["next"] = s.rawNext
AnchorRetained == s.phase \in {"walk","acquire","transfer","promote","cas","release"} => s.held["anchor"] = s.anchor
TailRetained == s.phase \in {"cas","release"} => s.held["tail"] = s.target
LeaseEpochProtected == ~AllReleased => s.opEpoch = s.epoch
ProofCoverage == Running => {n \in Records : s.proof[n].rank > 0} = s.authoritative
ProofScope == Running => \A n \in s.authoritative : s.proof[n].epoch = s.epoch /\ s.proof[n].rank > 0
SuffixProofPreserved == Running /\ s.switched => \A n \in {3,4} : Current(n)
AcceptedWritesCurrent == \A w \in s.writes : w.epoch = w.proofEpoch /\ w.currentRole
DetachedNoRank == Running => \A n \in s.e : s.proof[n].rank = 0
NoForwardCASWitness == ~(s.phase = "done" /\ s.writes # {})
NoBackwardWitness == ~s.backwardDone
NoAcquireBeforeReleaseWitness == ~(s.phase = "transfer" /\ s.held["next"] # 0 /\ s.held["hop"] # 0 /\ s.hop # s.anchor)
NoGenerationRejectWitness == ~s.rejectedGeneration
NoNormalReuseWitness == ~(6 \in s.reused)
NoEpochReplacementWitness == ~(Running /\ s.switched /\ Current(3) /\ Current(4))
NoStaleRejectedWitness == ~s.rejectedStale
NoBadBackwardRejectedWitness == ~s.rejectedBadHop
=============================================================================
