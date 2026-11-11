------------------------- MODULE CompletedMarkReads -------------------------
EXTENDS Integers, FiniteSets, TLC
CONSTANTS Fault, Exhaustive, MaxChanges, MaxFailures, MaxQueries
W == 3
MaxId == 23
End == MaxId + 1
Ids == 0..MaxId
Universe == {0, 1, 6, 7, 22, 23}
Images == IF Exhaustive THEN SUBSET Universe ELSE
    {{}, {0}, {1}, {0,1}, {6,7}, {22,23}, {0,1,6,7,22,23}}
Leaf(i) == i \div W
Min(s) == CHOOSE x \in s : \A y \in s : x <= y
Succ(s, p) == IF {i \in s : i >= p} = {} THEN End
             ELSE Min({i \in s : i >= p})
Advance(i) == IF i = MaxId THEN (IF Fault = "Wrap" THEN 0 ELSE End)
              ELSE IF i = End THEN End ELSE i+1
VARIABLES live, overlay, root, store, manifest, revision, complete, poisoned,
          pos, cacheKey, bits, stamp, changes, failures, queries,
          expected, actual, before, after, event, hitSeen, missSeen,
          endSeen, maxSeen, sparseSeen, errorSeen, retrySeen, changeSeen,
          memberHitSeen, mixedSeen, lastKind
vars == <<live, overlay, root, store, manifest, revision, complete, poisoned,
          pos, cacheKey, bits, stamp, changes, failures, queries,
          expected, actual, before, after, event, hitSeen, missSeen,
          endSeen, maxSeen, sparseSeen, errorSeen, retrySeen, changeSeen,
          memberHitSeen, mixedSeen, lastKind>>
Tag == <<root, store, manifest, revision>>
Eligible == complete /\ ~poisoned
Cached == cacheKey >= 0
(* Correct implementation ends the borrowed session at EVERY boundary below.
   Faults deliberately retain that old session. No pointer/epoch-only identity. *)
Init ==
    /\ live \in Images /\ overlay = {}
    /\ root = 0 /\ store = 0 /\ manifest = 0 /\ revision = 0
    /\ complete = TRUE /\ poisoned = FALSE /\ pos = 0
    /\ cacheKey = -1 /\ bits = {} /\ stamp = <<0,0,0,0>>
    /\ changes = 0 /\ failures = 0 /\ queries = 0
    /\ expected = End /\ actual = End /\ before = 0 /\ after = 0
    /\ event = "Init" /\ lastKind = "None"
    /\ hitSeen = FALSE /\ missSeen = FALSE /\ endSeen = FALSE
    /\ maxSeen = FALSE /\ sparseSeen = FALSE /\ errorSeen = FALSE
    /\ retrySeen = FALSE /\ changeSeen = FALSE /\ memberHitSeen = FALSE
    /\ mixedSeen = FALSE

ReadNext ==
    /\ (Eligible \/ Fault = "Guard") /\ pos # End
    /\ LET inCache == IF Cached THEN {i \in bits : i >= pos} ELSE {}
           hit == Cached /\ (IF Fault = "LaterLeaf" THEN Leaf(pos) <= cacheKey ELSE Leaf(pos) = cacheKey) /\ inCache # {}
           start == IF Cached /\ (IF Fault = "LaterLeaf" THEN Leaf(pos) <= cacheKey ELSE Leaf(pos) = cacheKey) /\ inCache = {}
                    THEN (cacheKey+1)*W ELSE pos
           fresh == Succ(live, start)
           value == IF hit THEN Min(inCache) ELSE fresh
           loaded == IF value = End THEN {} ELSE {i \in live : Leaf(i)=Leaf(value)}
       IN /\ expected' = Succ(live, pos) /\ actual' = value
          /\ before' = pos /\ after' = Advance(value) /\ pos' = after'
          /\ cacheKey' = IF value = End THEN -1 ELSE Leaf(value)
          /\ bits' = IF Fault = "ConsumeMask" THEN
                        (IF hit THEN bits ELSE loaded) \ {value}
                     ELSE IF hit THEN bits ELSE loaded
          /\ stamp' = IF hit THEN stamp ELSE Tag
          /\ event' = "Next"
          /\ hitSeen' = (hitSeen \/ hit) /\ missSeen' = (missSeen \/ ~hit)
          /\ endSeen' = (endSeen \/ value = End)
          /\ maxSeen' = (maxSeen \/ value = MaxId)
          /\ sparseSeen' = (sparseSeen \/ (value # End /\ Leaf(value) > Leaf(pos)))
          /\ retrySeen' = (retrySeen \/ errorSeen)
          /\ mixedSeen' = (mixedSeen \/ (hit /\ lastKind = "Contains"))
    /\ lastKind' = "Next"
    /\ UNCHANGED <<live, overlay, root, store, manifest, revision, complete,
                   poisoned, changes, failures, queries, errorSeen, changeSeen,
                   memberHitSeen>>

Contains ==
    /\ (Eligible \/ Fault = "Guard") /\ queries < MaxQueries
    /\ \E id \in Ids :
        LET hit == Cached /\ cacheKey = Leaf(id)
            loaded == {i \in live : Leaf(i)=Leaf(id)}
            source == IF hit THEN bits ELSE loaded
        IN /\ expected' = IF id \in live THEN 1 ELSE 0
           /\ actual' = IF id \in source THEN 1 ELSE 0
           /\ cacheKey' = Leaf(id) /\ bits' = source
           /\ stamp' = IF hit THEN stamp ELSE Tag
           /\ memberHitSeen' = (memberHitSeen \/ hit)
           /\ mixedSeen' = (mixedSeen \/ (hit /\ lastKind = "Next"))
           /\ hitSeen' = (hitSeen \/ hit) /\ missSeen' = (missSeen \/ ~hit)
    /\ queries' = queries+1 /\ before' = pos /\ after' = pos
    /\ event' = "Contains" /\ lastKind' = "Contains"
    /\ retrySeen' = (retrySeen \/ errorSeen)
    /\ UNCHANGED <<live, overlay, root, store, manifest, revision, complete,
                   poisoned, pos, changes, failures, endSeen, maxSeen, sparseSeen,
                   errorSeen, changeSeen>>

(* Any failed load/validation aborts this session, clears its cache and leaves
   the caller's logical cursor unchanged; retry starts a fresh session. *)
ReadError ==
    /\ Eligible /\ failures < MaxFailures
    /\ failures' = failures+1 /\ event' = "Error"
    /\ before' = pos /\ after' = IF Fault = "ErrorAdvance" /\ pos < End
                                  THEN pos+1 ELSE pos
    /\ pos' = after' /\ cacheKey' = -1 /\ bits' = {}
    /\ errorSeen' = TRUE
    /\ UNCHANGED <<live, overlay, root, store, manifest, revision, complete,
                   poisoned, stamp, changes, queries, expected, actual,
                   hitSeen, missSeen, endSeen, maxSeen, sparseSeen, retrySeen,
                   changeSeen, memberHitSeen, mixedSeen, lastKind>>

Boundary(kind, image) ==
    /\ changes < MaxChanges
    /\ LET retain == Fault = kind
           published == kind \in {"Root", "Store", "Flush"}
       IN /\ live' = IF published THEN image ELSE live
          /\ overlay' = IF kind = "Dirty" THEN image ELSE {}
          /\ root' = IF kind \in {"Root", "Flush"} THEN root+1 ELSE root
          /\ store' = IF kind = "Store" THEN store+1 ELSE store
          /\ manifest' = IF kind \in {"Manifest", "Flush"} THEN manifest+1 ELSE manifest
          /\ revision' = revision+1
          /\ cacheKey' = IF retain THEN cacheKey ELSE -1
          /\ bits' = IF retain THEN bits ELSE {}
    /\ complete' = (kind # "Partial") /\ poisoned' = (kind = "Poison")
    /\ changes' = changes+1 /\ changeSeen' = TRUE
    /\ event' = kind
    /\ UNCHANGED <<pos, stamp, failures, queries, expected, actual, before, after,
                   hitSeen, missSeen, endSeen, maxSeen, sparseSeen, errorSeen,
                   retrySeen, memberHitSeen, mixedSeen, lastKind>>

Reject ==
    /\ ~Eligible /\ event # "Rejected"
    /\ event' = "Rejected" /\ before' = pos /\ after' = pos
    /\ cacheKey' = -1 /\ bits' = {}
    /\ UNCHANGED <<live, overlay, root, store, manifest, revision, complete,
                   poisoned, pos, stamp, changes, failures, queries, expected,
                   actual, hitSeen, missSeen, endSeen, maxSeen, sparseSeen,
                   errorSeen, retrySeen, changeSeen, memberHitSeen, mixedSeen, lastKind>>
Exhausted ==
    /\ Eligible /\ pos = End /\ event # "Exhausted"
    /\ expected' = End /\ actual' = End /\ before' = End /\ after' = End
    /\ event' = "Exhausted"
    /\ UNCHANGED <<live, overlay, root, store, manifest, revision, complete,
                   poisoned, pos, cacheKey, bits, stamp, changes, failures,
                   queries, hitSeen, missSeen, endSeen, maxSeen, sparseSeen,
                   errorSeen, retrySeen, changeSeen, memberHitSeen, mixedSeen, lastKind>>
Next == Exhausted \/ ReadNext \/ Contains \/ ReadError \/ Reject
        \/ (\E kind \in {"Root", "Manifest", "Store", "Flush", "Dirty", "Slice", "Partial", "Poison"},
               image \in Images : Boundary(kind, image))
Spec == Init /\ [][Next]_vars
TypeOK == /\ live \subseteq Ids /\ bits \subseteq Ids /\ overlay \subseteq Ids
          /\ pos \in 0..End /\ cacheKey \in -1..Leaf(MaxId)
          /\ complete \in BOOLEAN /\ poisoned \in BOOLEAN
          /\ changes \in 0..MaxChanges /\ failures \in 0..MaxFailures
          /\ queries \in 0..MaxQueries
          /\ {hitSeen, missSeen, endSeen, maxSeen, sparseSeen, errorSeen,
              retrySeen, changeSeen, memberHitSeen, mixedSeen} \subseteq BOOLEAN
SameResult == event \in {"Next", "Contains", "Exhausted"} => expected = actual
CursorContract == /\ (event = "Next" => after = (IF actual >= MaxId THEN End ELSE actual+1))
                  /\ (event \in {"Error", "Rejected", "Contains", "Exhausted"} => after = before)
ScopeBound == Cached => stamp = Tag
FullLeaf == Cached => bits = {i \in live : Leaf(i) = cacheKey}
Authorized == event \in {"Next", "Contains", "Exhausted"} => Eligible
NoHitWitness == ~hitSeen
NoMixedWitness == ~mixedSeen
NoMaxWitness == ~maxSeen
NoSparseWitness == ~sparseSeen
NoEmptyWitness == ~endSeen
NoRetryWitness == ~retrySeen
NoSwapWitness == ~(changeSeen /\ event = "Contains" /\ store = 1)
NoFlushWitness == ~(changeSeen /\ event = "Next" /\ root = 1 /\ manifest = 1)
NoExhaustedWitness == event # "Exhausted"
NoRejectWitness == event # "Rejected"
=============================================================================
