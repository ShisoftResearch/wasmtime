--------------------------- MODULE Concurrency ---------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, MaxCrashes
VARIABLE s
vars == <<s>>
Owners == {1, 2}
Words == {"x", "y"}  \* Two atomic words in ONE cache line.
Zero == [w \in Words |-> 0]
Max(a,b) == IF a > b THEN a ELSE b
\* History indices are coherence stamps, never payload comparisons.
Value(h,v) == [w \in Words |-> h[w][v[w]+1]]
Init == s = [v |-> Zero, d |-> Zero, high |-> Zero,
 h |-> [w \in Words |-> <<0>>], bytes |-> Zero,
 pc |-> [o \in Owners |-> 0], req |-> <<>>, pending |-> {},
 fences |-> {}, acks |-> {}, epoch |-> 0, winners |-> {},
 badEpoch |-> FALSE, badSnapshot |-> FALSE, partial |-> FALSE, superseded |-> FALSE,
 late |-> FALSE, staleRejected |-> FALSE, casRejected |-> FALSE]
\* CAS expected=0 is one indivisible visible operation. The negative splits
\* its logical validation from serialization by accepting a stale expected=0.
CAS(o) == /\ s.pc[o] = 0
 /\ LET ok == s.h["x"][s.v["x"]+1] = 0 \/ Fault = "nonlinearCAS"
    IN s' = [s EXCEPT !.pc[o] = 1,
      !.v["x"] = IF ok THEN Len(s.h["x"]) ELSE @,
      !.h["x"] = IF ok THEN Append(@,o) ELSE @,
      !.winners = IF ok THEN @ \cup {o} ELSE @,
      !.casRejected = @ \/ ~ok]
Store(o) == /\ s.pc[o] = 1
 /\ s' = [s EXCEPT !.v["y"] = Len(s.h["y"]),
                    !.h["y"] = Append(@,o), !.pc[o] = 2]
Snapshot(o) == /\ s.pc[o] = 2
 /\ LET id == Len(s.req)+1
        r == [owner |-> o, epoch |-> s.epoch, stamp |-> s.v,
              image |-> Value(s.h,s.v)]
    IN s' = [s EXCEPT !.req = Append(@,r),
       !.pending = @ \cup {<<id,w>> : w \in Words}, !.pc[o] = 3]
\* Each token records an issue watermark, not a dynamically growing queue.
Begin(o) == /\ s.pc[o] = 3
 /\ s' = [s EXCEPT !.fences = @ \cup
             {[owner |-> o, epoch |-> s.epoch, mark |-> Len(s.req)]},
                    !.pc[o] = 4]
\* A second request AFTER fence issue must not enlarge that fence's scope.
LateSnapshot(o) == /\ s.pc[o] = 4 /\ s.epoch = 0
 /\ LET id == Len(s.req)+1
        r == [owner |-> o, epoch |-> s.epoch, stamp |-> s.v,
              image |-> Value(s.h,s.v)]
    IN s' = [s EXCEPT !.req = Append(@,r),
       !.pending = @ \cup {<<id,w>> : w \in Words}, !.pc[o] = 5]
Covered(f) == {i \in 1..f.mark : s.req[i].owner = f.owner
                                      /\ s.req[i].epoch = f.epoch}
Satisfied(f) == \A i \in Covered(f): \A w \in Words:
                                                s.d[w] >= s.req[i].stamp[w]
Ack(f) == /\ f \in s.fences \ s.acks
 /\ (f.epoch = s.epoch \/ Fault = "staleEpochAck")
 /\ (Satisfied(f) \/ Fault = "falseAck")
 /\ s' = [s EXCEPT !.acks = @ \cup {f}, !.badEpoch = @ \/ (f.epoch # s.epoch),
       !.late = @ \/ (\E p \in s.pending:
           p[1] > f.mark /\ s.req[p[1]].owner = f.owner)]
RejectStale(f) == /\ f \in s.fences /\ f.epoch # s.epoch
 /\ ~s.staleRejected
 /\ s' = [s EXCEPT !.staleRejected = TRUE]
\* Retirement of an obsolete snapshot counts as completion without writing.
Drain(p) == /\ p \in s.pending
 /\ LET i == p[1]
        w == p[2]
        old == s.req[i].stamp[w]
        chosen == IF Fault = "liveDrain" THEN s.v[w] ELSE old
        obsolete == old < s.d[w]
        apply == chosen >= s.d[w] \/ Fault = "regress"
    IN s' = [s EXCEPT
      !.pending = @ \ {p},
      !.d[w] = IF apply THEN chosen ELSE @,
      !.bytes[w] = IF apply THEN
          (IF Fault = "liveDrain" THEN s.h[w][chosen+1]
           ELSE s.req[i].image[w]) ELSE @,
      !.high[w] = Max(@,chosen),
      !.badSnapshot = @ \/ (~obsolete /\ chosen # old),
      !.partial = @ \/ (chosen > s.d[w] /\
        (\E q \in s.pending \ {p}: q[1] = i
           /\ s.req[i].stamp[q[2]] > s.d[q[2]])),
      !.superseded = @ \/ obsolete]
\* Spontaneous eviction completes a current word without an explicit CLWB.
Evict(w) == /\ s.v[w] > s.d[w]
 /\ s' = [s EXCEPT !.d[w] = s.v[w], !.high[w] = s.v[w],
                    !.bytes[w] = s.h[w][s.v[w]+1]]
Crash == /\ s.epoch < MaxCrashes
 /\ s' = [s EXCEPT !.epoch = @+1, !.v = s.d, !.pending = {},
                    !.pc = [o \in Owners |-> 3]]
\* Recovery reuses durable stamps but never reuses old operation identities.
\* No new application CAS/store after crash: the bounded workload is aborted.
\* Recovery fences/late snapshots can themselves suffer the second crash.
Next == (\E o \in Owners: CAS(o) \/ Store(o) \/ Snapshot(o)
                              \/ Begin(o) \/ LateSnapshot(o))
     \/ (\E p \in s.pending: Drain(p))
     \/ (\E w \in Words: Evict(w))
     \/ (\E f \in s.fences: Ack(f) \/ RejectStale(f)) \/ Crash
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.epoch \in 0..MaxCrashes
 /\ s.pc \in [Owners -> 0..5]
 /\ \A w \in Words: /\ s.v[w] \in 0..(Len(s.h[w])-1)
                      /\ s.d[w] \in 0..(Len(s.h[w])-1)
 /\ \A p \in s.pending: /\ p[1] \in 1..Len(s.req)
                         /\ p[2] \in Words
                         /\ s.req[p[1]].epoch = s.epoch
NoRegression == s.d = s.high
Provenance == /\ s.bytes = Value(s.h,s.d)
 /\ \A i \in 1..Len(s.req): s.req[i].image = Value(s.h,s.req[i].stamp)
ExactSnapshot == ~s.badSnapshot
FenceSound == \A f \in s.acks: Satisfied(f)
\* Ack epoch is checked at the transition, retained acks remain valid history.
EpochSafety == ~s.badEpoch
CASLinearizable == Cardinality(s.winners) <= 1
NoPartialWitness == ~s.partial
NoSupersededWitness == ~s.superseded
NoLateWitness == ~s.late
NoRecoveryWitness == ~(s.epoch = 2 /\ s.staleRejected /\ s.acks # {})
NoCASWitness == ~s.casRejected
=============================================================================
