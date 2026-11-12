------------------------- MODULE OffsetShortening -------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Fault, MaxCrashes, MaxCompressions, MaxGC, RecoveryMode, Scenario, SnapshotKind
Records == 1..5
CurrentUniverse == 1..4
EInventory == {5}
(* All records share logical ID 7. Physical 5 is a detached historical fork.
   Neither timestamps nor logical versions give the required strict order. *)
LogicalID(n) == 7
Timestamp(n) == IF n = 1 THEN 0 ELSE IF n = 4 THEN 2 ELSE 1
LogicalVersion(n) == IF n = 1 THEN 1 ELSE IF n = 4 THEN 3 ELSE 2
Zero == [n \in Records |-> 0]
Unknown == [component |-> 0, rank |-> 0, generation |-> 0]
Proof(c,r,g) == [component |-> c, rank |-> r, generation |-> g]
AsSet(q) == {q[i] : i \in 1..Len(q)}
Reverse(q) == [i \in 1..Len(q) |-> q[Len(q)-i+1]]
VARIABLE s
vars == <<s>>
RECURSIVE Back(_,_,_)
Back(pred,n,bound) == IF n = 0 \/ bound = 0 THEN <<>>
                     ELSE <<n>> \o Back(pred,pred[n],bound-1)
HistoryPath == Reverse(Back(s.history,s.tail,5))
CurrentMembers == AsSet(HistoryPath)
ProvedCurrent == {n \in Records : s.proof[n].component = 1}
Index(q,n) == CHOOSE i \in 1..Len(q) : q[i] = n
Pick(q,visible) == IF AsSet(q) \cap visible = {} THEN 0
                  ELSE q[CHOOSE i \in 1..Len(q) : q[i] \in visible /\
                                  \A j \in 1..(i-1) : q[j] \notin visible]
(* Explicit topology validation precedes proof minting. The scan itself reads
   predecessor fields; this checks root, uniqueness, membership, generation,
   and every adjacency. It does not compare arbitrary rank guesses. *)
ValidTopology(q,tip) == /\ Len(q) > 0 /\ q[1] = 1 /\ q[Len(q)] = tip
    /\ Cardinality(AsSet(q)) = Len(q)
    /\ AsSet(q) \subseteq s.present
    /\ \A i \in 1..Len(q) :
        /\ s.generation[q[i]] = 1 /\ LogicalID(q[i]) = 7
        /\ s.pred[q[i]] = IF i = 1 THEN 0 ELSE q[i-1]
Init == s = [mode |-> "auth", pred |-> [Zero EXCEPT ![2] = 1, ![5] = 1],
    history |-> [Zero EXCEPT ![2] = 1, ![5] = 1],
    present |-> {1,2,5}, generation |-> [n \in Records |-> 1], tail |-> 2,
    state |-> [n \in Records |-> IF n \in {1,2,5} THEN "committed" ELSE "absent"],
    fwd |-> [Zero EXCEPT ![1] = 2], saved |-> Zero,
    proof |-> [n \in Records |-> Unknown], scan |-> <<>>, scanAt |-> 2,
    writer |-> 0, crashes |-> 0, compressions |-> 0, gc |-> 0,
    cphase |-> "idle", csrc |-> 0, expected |-> 0, walk |-> 0, target |-> 0,
    rphase |-> "idle", rcur |-> 0, anchor |-> 0, visible |-> {}, result |-> 0,
    snapshot |-> "none", reads |-> 0, eRead |-> 0,
    triedForeign |-> FALSE, triedBack |-> FALSE, rejectedForeign |-> FALSE,
    rejectedBack |-> FALSE, shortened |-> FALSE, repeat |-> FALSE,
    racedAppend |-> FALSE, skippedAbort |-> FALSE, skippedPending |-> FALSE, recovered |-> FALSE]
Running == s.mode = "run"
ReadEnabled == Scenario \in {"snapshot","recovery","all"}
InputEnabled == Scenario \in {"inputs","all"}
EEnabled == Scenario \in {"E","all"}
AuthenticateStep == /\ s.mode = "auth" /\ s.scanAt # 0
    /\ s.scanAt \in s.present /\ s.scanAt \notin AsSet(s.scan)
    /\ s' = [s EXCEPT !.scan = Append(@,s.scanAt), !.scanAt = s.pred[s.scanAt]]
AuthenticatePublish == /\ s.mode = "auth" /\ s.scanAt = 0
    /\ LET path == Reverse(s.scan) IN
       /\ ValidTopology(path,s.tail) /\ ValidTopology(<<1,5>>,5)
       /\ s' = [s EXCEPT !.mode = "run",
           !.proof = [n \in Records |-> IF n \in AsSet(path)
              THEN Proof(1,Index(path,n),s.generation[n])
              ELSE IF n = 5 THEN Proof(2,2,s.generation[5]) ELSE Unknown],
           !.fwd = IF s.crashes = 0 THEN s.fwd
              ELSE IF Fault = "TrustSaved" THEN s.saved
              ELSE [n \in Records |-> IF n \notin AsSet(path) \/ n = s.tail THEN 0
                   ELSE IF RecoveryMode = "compressed" THEN s.tail
                   ELSE path[Index(path,n)+1]],
           !.recovered = s.crashes > 0]
(* Runtime acceptance uses only authenticated physical proof metadata. The
   independent history/ancestry oracle is used in invariants, never here. *)
Authenticated(n) == n \in s.present /\ s.proof[n].component # 0
                  /\ s.proof[n].generation = s.generation[n]
VerifiedDescendant(src,dst) == /\ Authenticated(src) /\ Authenticated(dst)
    /\ LogicalID(src) = LogicalID(dst)
    /\ (Fault = "BypassComponent" \/
        (s.proof[src].component = 1 /\ s.proof[dst].component = 1))
    /\ (Fault = "Backward" \/ s.proof[dst].rank > s.proof[src].rank)
BeginAppend == /\ Running /\ s.writer = 0
    /\ \E n \in {3,4} : s.state[n] = "absent" /\ n = s.tail+1
                           /\ s' = [s EXCEPT !.writer = n]
RegisterAppend == /\ Running /\ s.writer # 0
    /\ s.state[s.writer] = "absent" /\ s.fwd[s.tail] = 0
    /\ Authenticated(s.tail) /\ s.proof[s.tail].component = 1
    /\ LET n == s.writer IN s' = [s EXCEPT
        !.pred[n] = s.tail, !.history[n] = s.tail, !.present = @ \cup {n},
        !.state[n] = "pending", !.proof[n] = Proof(1,s.proof[s.tail].rank+1,1),
        !.fwd[s.tail] = n, !.fwd[n] = 0, !.tail = n,
        !.racedAppend = @ \/ s.cphase = "cas"]
ReleaseGate == /\ Running /\ s.writer # 0 /\ s.state[s.writer] # "absent"
               /\ s' = [s EXCEPT !.writer = 0]
Resolve(n,outcome) == /\ Running /\ n \in {3,4} /\ s.state[n] = "pending"
    /\ s' = [s EXCEPT !.state[n] = outcome]
BeginCompression(src) == /\ Running /\ s.cphase = "idle"
    /\ s.compressions < MaxCompressions /\ src \in ProvedCurrent
    /\ (s.fwd[src] # 0 \/ Fault = "NullOverwrite")
    /\ s' = [s EXCEPT !.cphase = "walk", !.csrc = src,
        !.expected = s.fwd[src], !.walk = IF s.fwd[src] = 0 THEN src ELSE s.fwd[src],
        !.target = 0]
WalkCompression == /\ Running /\ s.cphase = "walk"
    /\ s.fwd[s.walk] # 0 /\ VerifiedDescendant(s.walk,s.fwd[s.walk])
    /\ s' = [s EXCEPT !.walk = s.fwd[s.walk]]
ObserveTail == /\ Running /\ s.cphase = "walk" /\ s.fwd[s.walk] = 0
    /\ s' = [s EXCEPT !.target = s.walk, !.cphase = "cas"]
CompressionCAS == /\ Running /\ s.cphase = "cas"
    /\ s.expected # 0 /\ s.fwd[s.csrc] = s.expected
    /\ VerifiedDescendant(s.csrc,s.target)
    /\ s' = [s EXCEPT !.fwd[s.csrc] = s.target, !.cphase = "idle",
        !.compressions = @ + 1,
        !.shortened = @ \/ s.expected # s.target,
        !.repeat = @ \/ (s.shortened /\ s.expected # s.target)]
CASMiss == /\ Running /\ s.cphase = "cas"
    /\ (s.fwd[s.csrc] # s.expected \/ s.expected = 0)
    /\ s' = [s EXCEPT !.cphase = "idle", !.compressions = @ + 1]
(* Deliberately broken mutant: a stale null observation authorizes an unchecked
   null store AFTER an append. A real CAS(0,...) would fail, not overwrite it. *)
BadNullOverwrite == /\ Running /\ Fault = "NullOverwrite" /\ s.cphase = "cas"
    /\ s.expected = 0 /\ s.fwd[s.csrc] # 0
    /\ s' = [s EXCEPT !.fwd[s.csrc] = 0, !.cphase = "idle"]
(* Adversarial raw candidates exercise the proof validator even if they cannot
   be produced by an honest observed-tail walk. Rejected inputs change no link. *)
TryForeign == /\ Running /\ InputEnabled /\ ~s.triedForeign
    /\ s' = [s EXCEPT !.triedForeign = TRUE,
        !.rejectedForeign = ~VerifiedDescendant(1,5),
        !.fwd[1] = IF VerifiedDescendant(1,5) THEN 5 ELSE @]
TryBackward == /\ Running /\ InputEnabled /\ ~s.triedBack
    /\ s' = [s EXCEPT !.triedBack = TRUE,
        !.rejectedBack = ~VerifiedDescendant(2,1),
        !.fwd[2] = IF VerifiedDescendant(2,1) THEN 1 ELSE @]
BeginRead(kind) == /\ Running /\ ReadEnabled /\ kind = SnapshotKind /\ s.rphase = "idle" /\ s.reads < 1
    /\ s' = [s EXCEPT !.rphase = "forward", !.rcur = 1, !.anchor = s.tail,
        !.visible = IF kind = "old" THEN {1}
                   ELSE {n \in CurrentUniverse : s.state[n] = "committed"},
        !.snapshot = kind, !.reads = @ + 1]
ReadForward == /\ Running /\ s.rphase = "forward" /\ s.fwd[s.rcur] # 0
    /\ VerifiedDescendant(s.rcur,s.fwd[s.rcur])
    /\ s' = [s EXCEPT !.rcur = s.fwd[s.rcur]]
BeginBackscan == /\ Running /\ s.rphase = "forward" /\ s.fwd[s.rcur] = 0
    /\ s' = [s EXCEPT !.rphase = "back"]
ReadBack == /\ Running /\ s.rphase = "back"
    /\ IF s.rcur = 0 \/ s.rcur \in s.visible
       THEN s' = [s EXCEPT !.rphase = "done", !.result = s.rcur]
       ELSE s' = [s EXCEPT !.rcur = s.pred[s.rcur],
           !.skippedAbort = @ \/ s.state[s.rcur] = "aborted",
           !.skippedPending = @ \/ s.state[s.rcur] = "pending"]
ProbeE == /\ Running /\ EEnabled /\ s.eRead = 0 /\ 5 \in s.present
          /\ s' = [s EXCEPT !.eRead = 5]
NormalizeGC == /\ Running /\ s.writer = 0 /\ s.gc < MaxGC
    /\ s' = [s EXCEPT !.gc = @ + 1,
        !.fwd = [n \in Records |-> IF n \in ProvedCurrent /\ n # s.tail
                                 THEN s.tail ELSE 0]]
BadDropPredecessor == /\ Running /\ Fault = "DropOld" /\ s.gc > 0 /\ s.tail > 2
    /\ s.pred[s.tail] # 0 /\ s' = [s EXCEPT !.pred[s.tail] = 0]
ActiveHops == (IF s.cphase \in {"walk","cas"}
                 THEN {s.csrc,s.expected,s.walk,s.target} \ {0} ELSE {})
              \cup (IF s.rphase \in {"forward","back"} THEN {s.rcur} \ {0} ELSE {})
BadReuseE == /\ Running /\ Fault = "FreeE" /\ s.gc > 0 /\ s.generation[5] = 1
            /\ s' = [s EXCEPT !.generation[5] = 2]
BadReuseHop == /\ Running /\ Fault = "FreeHop" /\ s.gc > 0
    /\ \E n \in ActiveHops \ {1,s.tail} : s.generation[n] = 1
        /\ n \notin {s.fwd[x] : x \in ProvedCurrent}
        /\ s' = [s EXCEPT !.generation[n] = 2]
Crash == /\ Running /\ s.crashes < MaxCrashes
    /\ s' = [s EXCEPT !.mode = "auth", !.crashes = @ + 1,
        !.saved = [s.fwd EXCEPT ![1] = 5], !.fwd = Zero,
        !.proof = [n \in Records |-> Unknown], !.scan = <<>>, !.scanAt = s.tail,
        !.writer = 0, !.cphase = "idle", !.rphase = "idle", !.eRead = 0,
        !.state = [n \in Records |-> IF s.state[n] = "pending" THEN "aborted" ELSE s.state[n]]]
Next == AuthenticateStep \/ AuthenticatePublish \/ BeginAppend \/ RegisterAppend \/ ReleaseGate
    \/ (\E n \in {3,4}, o \in {"committed","aborted"} : Resolve(n,o))
    \/ (\E n \in Records : BeginCompression(n)) \/ WalkCompression \/ ObserveTail
    \/ CompressionCAS \/ CASMiss \/ BadNullOverwrite \/ TryForeign \/ TryBackward
    \/ (\E k \in {"old","new"} : BeginRead(k)) \/ ReadForward \/ BeginBackscan \/ ReadBack
    \/ ProbeE \/ NormalizeGC \/ BadDropPredecessor \/ BadReuseE \/ BadReuseHop \/ Crash
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.present \subseteq Records /\ s.tail \in CurrentUniverse
    /\ s.pred \in [Records -> 0..5] /\ s.fwd \in [Records -> 0..5]
CanonicalImmutable == \A n \in s.present : s.pred[n] = s.history[n]
ProofDerived == Running => /\ ProvedCurrent = CurrentMembers
    /\ \A n \in ProvedCurrent : s.proof[n] = Proof(1,Index(HistoryPath,n),s.generation[n])
CacheRoutes == Running => \A n \in CurrentMembers : s.fwd[n] # 0 =>
    /\ s.fwd[n] \in CurrentMembers
    /\ Index(HistoryPath,s.fwd[n]) > Index(HistoryPath,n)
TailNotLost == Running => \A n \in CurrentMembers : (s.fwd[n] = 0) = (n = s.tail)
SnapshotExact == Running /\ s.rphase = "done" =>
    s.result = Pick(Back(s.history,s.anchor,5),s.visible)
EProtected == s.generation[5] = 1 /\ 5 \in s.present
HopProtected == Running => \A n \in ActiveHops : n \in s.present /\ s.generation[n] = 1
EIndependent == s.eRead # 0 => s.eRead \in EInventory
NoOldReadWitness == ~(Running /\ s.rphase = "done" /\ s.snapshot = "old" /\ s.result = 1 /\ s.shortened)
NoNewReadWitness == ~(Running /\ s.rphase = "done" /\ s.snapshot = "new" /\ s.result = 4 /\ s.shortened)
NoRepeatWitness == ~s.repeat
NoRaceWitness == ~s.racedAppend
NoAbortSkipWitness == ~(s.skippedAbort /\ s.rphase = "done")
NoPendingSkipWitness == ~(s.skippedPending /\ s.rphase = "done")
NoGCWitness == ~(s.gc > 0 /\ s.tail = 4 /\ s.fwd[1] = 4)
NoRecoveryWitness == ~s.recovered
NoRejectedForkWitness == ~s.rejectedForeign
NoRejectedBackWitness == ~s.rejectedBack
NoEAfterGCWitness == ~(s.eRead = 5 /\ s.gc > 0 /\ s.fwd[1] = s.tail)
=============================================================================
