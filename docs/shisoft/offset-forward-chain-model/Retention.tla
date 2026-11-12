--------------------------- MODULE Retention ---------------------------
EXTENDS Naturals, Integers, FiniteSets
CONSTANTS Fault, Witness
Nodes == 0..2
None == -1
VARIABLES live, next, gen, added, eHeld, alias1, busy, cursor, snap, best,
          done, result, checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead
vars == <<live, next, gen, added, eHeld, alias1, busy, cursor, snap, best,
          done, result, checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
InitialNext == [n \in Nodes |-> IF n = 0 THEN 1 ELSE None]
RepairNext == [n \in Nodes |-> IF n = 0 THEN (IF checkpoint THEN 2 ELSE 1)
                            ELSE IF n = 1 /\ added /\ ~checkpoint THEN 2 ELSE None]
RECURSIVE Walk(_, _, _)
Walk(links, a, fuel) == IF fuel = 0 \/ a = None THEN {}
                       ELSE {a} \cup Walk(links, links[a], fuel - 1)
EWalk == Walk(IF Fault = "e-live" THEN next ELSE InitialNext, 0, 4)
Admit(n, g) == n \in live /\ (Fault = "ignore-generation" \/ gen[n] = g)
Barrier == ~busy \/ Fault = "gc-active-hop"
NoE == ~eHeld \/ Fault = "gc-e"
NoAlias == ~alias1 \/ Fault = "gc-alias"
Init == /\ live = {0, 1} /\ next = InitialNext /\ gen = [n \in Nodes |-> 0]
        /\ added = FALSE /\ eHeld = TRUE /\ alias1 = TRUE
        /\ busy = FALSE /\ cursor = None /\ snap = 1 /\ best = None
        /\ done = FALSE /\ result = None /\ checkpoint = FALSE
        /\ shortened = FALSE /\ reused = FALSE
        /\ running = TRUE /\ crashed = FALSE /\ recovered = FALSE /\ appendDuringRead = FALSE
Append == /\ running /\ ~added /\ ~checkpoint
          /\ appendDuringRead' = busy
          /\ added' = TRUE /\ live' = live \cup {2} /\ next' = [next EXCEPT ![1] = 2]
          /\ UNCHANGED <<gen, eHeld, alias1, busy, cursor, snap, best, done, result,
                         checkpoint, shortened, reused, running, crashed, recovered>>
ReleaseE == /\ running /\ eHeld /\ eHeld' = FALSE
            /\ UNCHANGED <<live, next, gen, added, alias1, busy, cursor, snap, best,
                           done, result, checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
ReleaseAlias == /\ running /\ alias1 /\ alias1' = FALSE
                /\ UNCHANGED <<live, next, gen, added, eHeld, busy, cursor, snap, best,
                               done, result, checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
Begin == /\ running /\ ~busy /\ ~done
         /\ busy' = TRUE /\ cursor' = 0 /\ snap' = IF added THEN 2 ELSE 1
         /\ best' = None
         /\ UNCHANGED <<live, next, gen, added, eHeld, alias1, done, result,
                        checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
Hop == /\ running /\ busy /\ cursor # None /\ Admit(cursor, 0)
       /\ best' = IF cursor <= snap /\ cursor > best THEN cursor ELSE best
       /\ cursor' = next[cursor]
       /\ UNCHANGED <<live, next, gen, added, eHeld, alias1, busy, snap, done, result,
                      checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
Finish == /\ running /\ busy /\ cursor = None
          /\ busy' = FALSE /\ done' = TRUE /\ result' = best
          /\ UNCHANGED <<live, next, gen, added, eHeld, alias1, cursor, snap, best,
                         checkpoint, shortened, reused, running, crashed, recovered, appendDuringRead>>
Checkpoint ==
    /\ running /\ added /\ ~checkpoint /\ Barrier /\ NoE /\ NoAlias
    \* Atomic durable replacement topology seal, not an in-place predecessor edit.
    /\ checkpoint' = TRUE
    /\ UNCHANGED <<live, next, gen, added, eHeld, alias1, busy, cursor, snap, best,
                   done, result, shortened, reused, running, crashed, recovered, appendDuringRead>>
Shorten ==
    /\ running /\ added /\ ~shortened /\ Barrier /\ NoE /\ NoAlias
    /\ checkpoint \/ Fault = "no-checkpoint"
    /\ shortened' = TRUE /\ live' = live \ {1} /\ next' = [next EXCEPT ![0] = 2]
    /\ UNCHANGED <<gen, added, eHeld, alias1, busy, cursor, snap, best, done, result,
                   checkpoint, reused, running, crashed, recovered, appendDuringRead>>
Reuse == /\ running /\ shortened /\ ~reused
         /\ live' = live \cup {1} /\ gen' = [gen EXCEPT ![1] = 1] /\ reused' = TRUE
         /\ next' = [next EXCEPT ![1] = None]
         /\ UNCHANGED <<added, eHeld, alias1, busy, cursor, snap, best, done, result,
                        checkpoint, shortened, running, crashed, recovered, appendDuringRead>>
Crash == /\ running /\ ~crashed
         /\ running' = FALSE /\ crashed' = TRUE /\ busy' = FALSE /\ cursor' = None
         /\ next' = [n \in Nodes |-> None]
         /\ UNCHANGED <<live, gen, added, eHeld, alias1, snap, best, done, result,
                        checkpoint, shortened, reused, recovered, appendDuringRead>>
Recover == /\ ~running /\ running' = TRUE /\ recovered' = TRUE /\ next' = RepairNext
           /\ UNCHANGED <<live, gen, added, eHeld, alias1, busy, cursor, snap, best,
                          done, result, checkpoint, shortened, reused, crashed, appendDuringRead>>
Next == Append \/ ReleaseE \/ ReleaseAlias \/ Begin \/ Hop \/ Finish \/ Checkpoint \/
        Shorten \/ Reuse \/ Crash \/ Recover \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
TypeOK == /\ live \subseteq Nodes /\ next \in [Nodes -> Nodes \cup {None}]
          /\ gen \in [Nodes -> 0..1] /\ cursor \in Nodes \cup {None}
PinnedAlive == running /\ busy /\ cursor # None => Admit(cursor, 0)
AliasAlive == Admit(0, 0) /\ (alias1 => Admit(1, 0))
EView == running /\ eHeld => EWalk = {0, 1} /\ \A n \in EWalk : Admit(n, 0)
PathAlive == running => \A n \in Walk(next, 0, 4) : Admit(n, 0)
SnapshotRead == done => result = snap
RejectStale == reused => ~Admit(1, 0)
RecoveryInputs == shortened => checkpoint
OldAliasLatest == running /\ added => 2 \in Walk(next, 0, 4)
Target == CASE Witness = "gc-old-alias" -> running /\ shortened /\ added /\ OldAliasLatest
            [] Witness = "gc-reuse-recover" -> recovered /\ reused /\ running /\ OldAliasLatest /\ RejectStale
            [] Witness = "gc-e-frozen" -> added /\ eHeld /\ EView
            [] Witness = "gc-hop-append" -> done /\ snap = 1 /\ added /\ appendDuringRead /\ result = 1
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
