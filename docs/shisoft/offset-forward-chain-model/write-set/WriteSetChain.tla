------------------------- MODULE WriteSetChain -------------------------
(* Per-object publication gates for offset version chains (2026-11-28).

   ForwardChain.tla lets every transaction write every object, under one
   global prepare/publication gate. This module gives each transaction a
   write set W(t) and a set R(t) of unwritten objects its new records name
   (reference tails), and replaces the global gate by one gate per object:
   a transaction holds the gates of W(t), and only those, from preparation
   to publication. It checks what the global gate gave for free:

   - one physical successor per member (tails are chosen under the object's
     own gate);
   - unique chain timestamps, reserved while the gates are held, so every
     chain's committed members carry increasing timestamps;
   - a visibility watermark that passes a timestamp only once every smaller
     reserved timestamp is decided, so a snapshot at or below it never
     changes;
   - reference tails of unwritten objects that stop before a pending member.

   Faults (one per run, each expected to break one invariant):
   "floor-plus-one" (timestamp = watermark + 1, not reserved: today's
   single-version next_timestamp, which the floor advances on publication),
   "watermark-max" (watermark set to the publisher's own timestamp),
   "ref-pending" (a reference tail may name a pending member), "fork" (tail
   chosen at staging, before the gate). Variant "reserve-at-stage" (the
   timestamp reserved when the transaction stages, before its gates) is
   expected to pass: per-chain order then follows from the write-footprint
   validation at preparation, not from the gate. *)
EXTENDS Naturals, Integers, FiniteSets, TLC
CONSTANTS N, Objects, Shape, Fault, Witness, CrashLimit
Tx == 1..N
Nodes == 0..N
None == -1
Max(S) == CHOOSE x \in S : \A y \in S : y <= x
\* Write sets and reference sets of the bounded shapes.
a == CHOOSE o \in Objects : TRUE
b == CHOOSE o \in Objects : o # a
W(t) == CASE Shape = "disjoint" -> IF t = 1 THEN {a} ELSE IF t = 2 THEN {b} ELSE {a, b}
          [] Shape = "overlap"  -> IF t = 2 THEN {a, b} ELSE {a}
          [] Shape = "same"     -> {a}
R(t) == CASE Shape = "disjoint" -> IF t = 1 THEN {b} ELSE IF t = 2 THEN {a} ELSE {}
          [] Shape = "overlap"  -> IF t = 1 THEN {b} ELSE {}
          [] Shape = "same"     -> {b}
Decided == {"sealed", "done", "aborted", "rejected"}
VARIABLES phase, observed, stageTail, prev, ref, bodies, next, installed,
          reserved, clock, stamp, watermark, gate, seen, running, crashes
vars == <<phase, observed, stageTail, prev, ref, bodies, next, installed,
          reserved, clock, stamp, watermark, gate, seen, running, crashes>>

\* The committed writer of `o` with the greatest timestamp at or below `s`
\* (node 0, the initial version, has timestamp 0).
LatestAt(o, s) == LET w == {t \in Tx : o \in W(t) /\ stamp[t] > 0 /\ stamp[t] <= s}
                  IN IF w = {} THEN 0
                     ELSE CHOOSE t \in w : \A u \in w : stamp[u] <= stamp[t]
LatestCommitted(o) == LatestAt(o, N + N + 2)
RECURSIVE Fwd(_, _, _)
Fwd(o, x, k) == IF k = 0 \/ x = None THEN {} ELSE {x} \cup Fwd(o, next[o][x], k - 1)
RECURSIVE Back(_, _, _)
Back(o, x, k) == IF k = 0 \/ x = 0 THEN {x} ELSE {x} \cup Back(o, prev[x][o], k - 1)
Chain(o, x) == UNION {Fwd(o, y, N + 1) : y \in Back(o, x, N + 1)}
\* A snapshot read from any member of the chain: the committed member with
\* the greatest timestamp at or below `s`.
Read(o, x, s) == LET e == {t \in Chain(o, x) : t = 0 \/ (stamp[t] > 0 /\ stamp[t] <= s)}
                 IN IF e = {} THEN None
                    ELSE CHOOSE t \in e : \A u \in e : stamp[u] <= stamp[t]
Tail(o) == CHOOSE t \in Fwd(o, 0, N + 1) : next[o][t] = None
\* The reference tail of an unwritten object: walk the installed members and
\* stop before the first one whose transaction is not decided.
Pending(t) == t # 0 /\ phase[t] \notin Decided
RECURSIVE StopBefore(_, _, _)
StopBefore(o, x, k) == IF k = 0 \/ next[o][x] = None \/ Pending(next[o][x]) THEN x
                       ELSE StopBefore(o, next[o][x], k - 1)
RefTail(o) == IF Fault = "ref-pending" THEN Tail(o) ELSE StopBefore(o, 0, N + 1)
\* A reserved timestamp is decided when its owner has decided.
ValueDecided(v) == \E t \in Tx : reserved[t] = v /\ phase[t] \in Decided
FreeGates(t) == \A o \in W(t) : gate[o] = 0

Init == /\ phase = [t \in Tx |-> "unused"]
        /\ observed = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ stageTail = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ prev = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ ref = [t \in Tx |-> [o \in Objects |-> None]]
        /\ bodies = {} /\ installed = {}
        /\ next = [o \in Objects |-> [n \in Nodes |-> None]]
        /\ reserved = [t \in Tx |-> 0] /\ clock = 0
        /\ stamp = [n \in Nodes |-> 0] /\ watermark = 0
        /\ gate = [o \in Objects |-> 0]
        /\ seen = [o \in Objects |-> [v \in 0..0 |-> 0]]
        /\ running = TRUE /\ crashes = 0

Reserve(t) == IF Fault = "floor-plus-one"
              THEN /\ reserved' = [reserved EXCEPT ![t] = watermark + 1]
                   /\ UNCHANGED clock
              ELSE /\ reserved' = [reserved EXCEPT ![t] = clock + 1]
                   /\ clock' = clock + 1

Stage(t) == /\ running /\ phase[t] = "unused"
            /\ phase' = [phase EXCEPT ![t] = "staged"]
            /\ observed' = [observed EXCEPT ![t] = [o \in Objects |-> LatestCommitted(o)]]
            /\ stageTail' = [stageTail EXCEPT ![t] = [o \in Objects |-> Tail(o)]]
            /\ IF Fault = "reserve-at-stage" THEN Reserve(t) ELSE UNCHANGED <<reserved, clock>>
            /\ UNCHANGED <<prev, ref, bodies, next, installed, stamp, watermark,
                           gate, seen, running, crashes>>
\* Take the gates of W(t) (in a fixed order in the implementation; atomic
\* here), validate the write footprint, choose tails, reserve a timestamp.
Prepare(t) == /\ running /\ phase[t] = "staged" /\ FreeGates(t)
              /\ \A o \in W(t) : observed[t][o] = LatestCommitted(o)
              /\ gate' = [o \in Objects |-> IF o \in W(t) THEN t ELSE gate[o]]
              /\ phase' = [phase EXCEPT ![t] = "prepared"]
              /\ prev' = [prev EXCEPT ![t] = [o \in Objects |->
                   IF o \notin W(t) THEN 0
                   ELSE IF Fault = "fork" THEN stageTail[t][o] ELSE Tail(o)]]
              /\ ref' = [ref EXCEPT ![t] = [o \in Objects |->
                   IF o \in R(t) THEN RefTail(o) ELSE None]]
              /\ IF Fault = "reserve-at-stage" THEN UNCHANGED <<reserved, clock>> ELSE Reserve(t)
              /\ UNCHANGED <<observed, stageTail, bodies, next, installed, stamp,
                             watermark, seen, running, crashes>>
Reject(t) == /\ running /\ phase[t] = "staged" /\ FreeGates(t)
             /\ \E o \in W(t) : observed[t][o] # LatestCommitted(o)
             /\ phase' = [phase EXCEPT ![t] = "rejected"]
             /\ UNCHANGED <<observed, stageTail, prev, ref, bodies, next, installed,
                            reserved, clock, stamp, watermark, gate, seen, running, crashes>>
PersistBody(t, o) ==
    /\ running /\ o \in W(t) /\ gate[o] = t /\ phase[t] = "prepared" /\ <<t, o>> \notin bodies
    /\ bodies' = bodies \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, stageTail, prev, ref, next, installed, reserved,
                   clock, stamp, watermark, gate, seen, running, crashes>>
Install(t, o) ==
    /\ running /\ o \in W(t) /\ gate[o] = t /\ phase[t] = "prepared"
    /\ <<t, o>> \in bodies /\ <<t, o>> \notin installed
    /\ next' = [next EXCEPT ![o][prev[t][o]] = t]
    /\ installed' = installed \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, stageTail, prev, ref, bodies, reserved, clock,
                   stamp, watermark, gate, seen, running, crashes>>
Seal(t) ==
    /\ running /\ phase[t] = "prepared"
    /\ \A o \in W(t) : <<t, o>> \in installed
    /\ phase' = [phase EXCEPT ![t] = "sealed"]
    /\ stamp' = [stamp EXCEPT ![t] = reserved[t]]
    /\ UNCHANGED <<observed, stageTail, prev, ref, bodies, next, installed, reserved,
                   clock, watermark, gate, seen, running, crashes>>
Release(t) == gate' = [o \in Objects |-> IF gate[o] = t THEN 0 ELSE gate[o]]
Publish(t) ==
    /\ running /\ phase[t] = "sealed"
    /\ phase' = [phase EXCEPT ![t] = "done"]
    /\ Release(t)
    /\ IF Fault \in {"watermark-max", "floor-plus-one"} /\ stamp[t] > watermark
       THEN /\ watermark' = stamp[t]
            /\ seen' = [o \in Objects |-> [v \in 0..stamp[t] |->
                          IF v <= watermark THEN seen[o][v] ELSE LatestAt(o, v)]]
       ELSE UNCHANGED <<watermark, seen>>
    /\ UNCHANGED <<observed, stageTail, prev, ref, bodies, next, installed, reserved,
                   clock, stamp, running, crashes>>
Abort(t) ==
    /\ running /\ phase[t] = "prepared"
    /\ \A o \in W(t) : <<t, o>> \in bodies => <<t, o>> \in installed
    /\ phase' = [phase EXCEPT ![t] = "aborted"]
    /\ Release(t)
    /\ UNCHANGED <<observed, stageTail, prev, ref, bodies, next, installed, reserved,
                   clock, stamp, watermark, seen, running, crashes>>
\* The coordinator's ordered publication: pass the next timestamp once it
\* is decided (committed, or reserved by a transaction that aborted).
Advance ==
    /\ running /\ Fault \notin {"watermark-max", "floor-plus-one"} /\ watermark < clock
    /\ ValueDecided(watermark + 1)
    /\ watermark' = watermark + 1
    /\ seen' = [o \in Objects |-> [v \in 0..watermark + 1 |->
                  IF v <= watermark THEN seen[o][v] ELSE LatestAt(o, v)]]
    /\ UNCHANGED <<phase, observed, stageTail, prev, ref, bodies, next, installed,
                   reserved, clock, stamp, gate, running, crashes>>
\* A crash loses forward cells and gates; bodies and decisions (stamps) are
\* durable. Recovery rebuilds cells from predecessor words, aborts every
\* undecided transaction and restarts the clock above every timestamp.
Repair(o, p) == LET s == {t \in Tx : <<t, o>> \in bodies /\ prev[t][o] = p}
                IN IF s = {} THEN None ELSE CHOOSE t \in s : TRUE
Crash ==
    /\ running /\ crashes < CrashLimit
    /\ running' = FALSE /\ crashes' = crashes + 1
    /\ next' = [o \in Objects |-> [n \in Nodes |-> None]]
    /\ installed' = {} /\ gate' = [o \in Objects |-> 0]
    /\ UNCHANGED <<phase, observed, stageTail, prev, ref, bodies, reserved, clock,
                   stamp, watermark, seen>>
Recover ==
    /\ ~running
    /\ next' = [o \in Objects |-> [n \in Nodes |-> Repair(o, n)]]
    /\ installed' = bodies
    /\ phase' = [t \in Tx |-> IF stamp[t] > 0 THEN "done"
                   ELSE IF phase[t] = "unused" THEN "unused" ELSE "aborted"]
    /\ LET top == Max({stamp[n] : n \in Nodes} \cup {watermark})
       IN /\ watermark' = top /\ clock' = Max({top, clock})
          /\ seen' = [o \in Objects |-> [v \in 0..top |->
                        IF v <= watermark THEN seen[o][v] ELSE LatestAt(o, v)]]
    /\ running' = TRUE
    /\ UNCHANGED <<observed, stageTail, prev, ref, bodies, reserved, stamp, gate, crashes>>

Next == \/ \E t \in Tx : Stage(t) \/ Prepare(t) \/ Reject(t) \/ Seal(t) \/ Publish(t) \/ Abort(t)
        \/ \E t \in Tx, o \in Objects : PersistBody(t, o) \/ Install(t, o)
        \/ Advance \/ Crash \/ Recover
        \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars

TypeOK == /\ installed \subseteq bodies
          /\ next \in [Objects -> [Nodes -> Nodes \cup {None}]]
          /\ gate \in [Objects -> Nodes]
          /\ watermark <= clock + 1
\* Gates: a holder holds exactly the gates of its write set.
GateExclusive == \A o \in Objects : gate[o] # 0 => o \in W(gate[o]) /\ phase[gate[o]] \in {"prepared", "sealed"}
NoFork == \A o \in Objects, p \in Nodes :
            Cardinality({t \in Tx : <<t, o>> \in bodies /\ prev[t][o] = p}) <= 1
Ancestry == \A t \in Tx, o \in Objects : <<t, o>> \in bodies =>
              prev[t][o] # t /\ (prev[t][o] = 0 \/ <<prev[t][o], o>> \in bodies)
UniqueStamps == \A t, u \in Tx : t # u /\ stamp[t] > 0 /\ stamp[u] > 0 => stamp[t] # stamp[u]
\* Along each chain committed members carry increasing timestamps.
ChainOrder == \A t \in Tx, o \in Objects :
                <<t, o>> \in bodies /\ stamp[t] > 0 /\ prev[t][o] # 0 /\ stamp[prev[t][o]] > 0
                  => stamp[prev[t][o]] < stamp[t]
\* Every member of a chain answers a snapshot read as the per-object latest
\* committed writer at that snapshot.
ReadAgreement == running => \A o \in Objects : \A x \in Fwd(o, 0, N + 1), s \in 0..watermark :
                    Read(o, x, s) = LatestAt(o, s)
\* A snapshot at or below the watermark never changes once passed.
SnapshotStable == \A o \in Objects, v \in 0..watermark : seen[o][v] = LatestAt(o, v)
\* A committed record names only decided members of unwritten objects.
RefDecided == \A t \in Tx : phase[t] \in {"sealed", "done"} =>
                \A o \in R(t) : ref[t][o] = 0 \/ (ref[t][o] # None /\ phase[ref[t][o]] \in Decided)
ChainSafety == TypeOK /\ GateExclusive /\ NoFork /\ Ancestry /\ UniqueStamps /\ ChainOrder
               /\ ReadAgreement /\ SnapshotStable
Safety == ChainSafety /\ RefDecided

\* Witnesses (expected to be reachable: their negation is violated).
Concurrent == \E t, u \in Tx : t # u /\ phase[t] = "prepared" /\ phase[u] = "prepared"
OutOfOrder == \E t, u \in Tx : stamp[t] > 0 /\ stamp[u] > 0 /\ stamp[t] < stamp[u]
                /\ phase[u] = "done" /\ phase[t] = "sealed"
AbortGap == \E t, u \in Tx : phase[t] = "aborted" /\ reserved[t] > 0 /\ stamp[u] > reserved[t]
              /\ watermark >= stamp[u]
RefSkipsPending == \E t, u \in Tx : phase[t] \in {"sealed", "done"} /\ \E o \in R(t) :
                     ref[t][o] # None /\ next[o][ref[t][o]] = u /\ u # None /\ stamp[u] > 0
Target == CASE Witness = "concurrent" -> Concurrent
            [] Witness = "out-of-order" -> OutOfOrder
            [] Witness = "abort-gap" -> AbortGap
            [] Witness = "ref-skips-pending" -> RefSkipsPending
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
