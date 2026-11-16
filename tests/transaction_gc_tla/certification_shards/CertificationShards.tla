---------------------------- MODULE CertificationShards ----------------------------
(***************************************************************************)
(* Optimistic certification latches sharded by granule                     *)
(* (crates/wasmtime/src/runtime/transaction/concurrency/                   *)
(*  optimistic_certification.rs).                                          *)
(*                                                                         *)
(* An acquisition locks the shards of its footprint in ascending order,    *)
(* checking each shard's granules as it locks it. If all are compatible it *)
(* reserves every granule, then unlocks. If one shard blocks, it unlocks   *)
(* the others, rechecks the blocking shard under its lock, and if still    *)
(* blocked counts itself a waiter and waits on that shard's condition      *)
(* variable (one atomic step: wait releases the lock). Woken, it retakes   *)
(* the lock, uncounts itself, unlocks, and starts over. Release takes each *)
(* shard in turn, releases its latches, reads the waiter count, unlocks,   *)
(* and notifies all if the count was nonzero. Waits may wake spuriously.   *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS Txns, Granules, Shards,
          SkipNotify,       \* control: release never notifies
          NotifyWithoutCount, \* control: waiters register after the recheck lock is gone
          CheckUnlocked      \* control: an earlier shard is unlocked once checked

None == "none"
ShardOf == [g \in Granules |-> IF g = "g1" THEN "s1" ELSE "s2"]
Order == <<"s1", "s2">>   \* ascending shard order
ASSUME Shards = {"s1", "s2"} /\ Granules = {"g1", "g2"} /\ Txns = {"t1", "t2", "t3", "t4"}

\* Footprints: t1 writes g1; t2 reads g1 and g2; t3 writes g2; t4 writes
\* g2 and reads g1 (two shards, both modes).
Mode == [t \in Txns |-> CASE t = "t1" -> ("g1" :> "X")
                          [] t = "t2" -> ("g1" :> "S" @@ "g2" :> "S")
                          [] t = "t3" -> ("g2" :> "X")
                          [] t = "t4" -> ("g1" :> "S" @@ "g2" :> "X")]
GranulesOf(t) == DOMAIN Mode[t]
ShardList(t) == SelectSeq(Order, LAMBDA s : \E g \in GranulesOf(t) : ShardOf[g] = s)

VARIABLES
    writer, readers,  \* granule latches
    owner,            \* shard -> lock holder
    waiters,          \* shard -> counted waiters
    waitset,          \* shard -> transactions in its condition variable
    pc, cursor, blocked, notifyAt,
    waited            \* history: some acquisition waited and later held

vars == <<writer, readers, owner, waiters, waitset, pc, cursor, blocked,
          notifyAt, waited>>

Compatible(g, m) ==
    IF m = "S" THEN writer[g] = None ELSE writer[g] = None /\ readers[g] = {}

\* t's granules in shard s are all compatible.
ShardOk(t, s) == \A g \in GranulesOf(t) : ShardOf[g] = s => Compatible(g, Mode[t][g])

Init ==
    /\ writer = [g \in Granules |-> None]
    /\ readers = [g \in Granules |-> {}]
    /\ owner = [s \in Shards |-> None]
    /\ waiters = [s \in Shards |-> 0]
    /\ waitset = [s \in Shards |-> {}]
    /\ pc = [t \in Txns |-> "idle"]
    /\ cursor = [t \in Txns |-> 1]
    /\ blocked = [t \in Txns |-> None]
    /\ notifyAt = [t \in Txns |-> None]
    /\ waited = [t \in Txns |-> FALSE]

Begin(t) ==
    /\ pc[t] = "idle"
    /\ pc' = [pc EXCEPT ![t] = "acquire"]
    /\ cursor' = [cursor EXCEPT ![t] = 1]
    /\ UNCHANGED <<writer, readers, owner, waiters, waitset, blocked, notifyAt, waited>>

HeldBy(t) == {s \in Shards : owner[s] = t}

\* Lock the next shard of the footprint and check it.
AcquireStep(t) ==
    LET list == ShardList(t)
        s == list[cursor[t]] IN
    /\ pc[t] = "acquire"
    /\ cursor[t] <= Len(list)
    /\ owner[s] = None
    /\ IF ShardOk(t, s)
       THEN IF cursor[t] = Len(list)
            THEN \* Every shard held and checked: reserve all, unlock all.
                 /\ writer' = [g \in Granules |->
                        IF g \in GranulesOf(t) /\ Mode[t][g] = "X" THEN t ELSE writer[g]]
                 /\ readers' = [g \in Granules |->
                        IF g \in GranulesOf(t) /\ Mode[t][g] = "S"
                        THEN readers[g] \cup {t} ELSE readers[g]]
                 /\ owner' = [x \in Shards |-> IF owner[x] = t THEN None ELSE owner[x]]
                 /\ pc' = [pc EXCEPT ![t] = "hold"]
                 /\ UNCHANGED <<cursor, blocked>>
            ELSE /\ owner' = IF CheckUnlocked THEN owner ELSE [owner EXCEPT ![s] = t]
                 /\ cursor' = [cursor EXCEPT ![t] = @ + 1]
                 /\ UNCHANGED <<writer, readers, pc, blocked>>
       ELSE \* Keep the blocking shard only.
            /\ owner' = [x \in Shards |-> IF x = s THEN t
                                          ELSE IF owner[x] = t THEN None ELSE owner[x]]
            /\ blocked' = [blocked EXCEPT ![t] = s]
            /\ pc' = [pc EXCEPT ![t] = "recheck"]
            /\ UNCHANGED <<writer, readers, cursor>>
    /\ UNCHANGED <<waiters, waitset, notifyAt, waited>>

\* Under the blocking shard's lock: recheck, then wait or start over.
Recheck(t) ==
    LET s == blocked[t] IN
    /\ pc[t] = "recheck"
    /\ IF ShardOk(t, s)
       THEN /\ owner' = [owner EXCEPT ![s] = None]
            /\ pc' = [pc EXCEPT ![t] = "acquire"]
            /\ cursor' = [cursor EXCEPT ![t] = 1]
            /\ UNCHANGED <<waiters, waitset>>
       ELSE IF NotifyWithoutCount
            THEN \* Control: drop the lock, register later.
                 /\ owner' = [owner EXCEPT ![s] = None]
                 /\ pc' = [pc EXCEPT ![t] = "lateWait"]
                 /\ UNCHANGED <<cursor, waiters, waitset>>
            ELSE /\ waiters' = [waiters EXCEPT ![s] = @ + 1]
                 /\ waitset' = [waitset EXCEPT ![s] = @ \cup {t}]
                 /\ owner' = [owner EXCEPT ![s] = None]
                 /\ pc' = [pc EXCEPT ![t] = "wait"]
                 /\ UNCHANGED cursor
    /\ UNCHANGED <<writer, readers, blocked, notifyAt, waited>>

LateWait(t) ==
    LET s == blocked[t] IN
    /\ pc[t] = "lateWait"
    /\ waiters' = [waiters EXCEPT ![s] = @ + 1]
    /\ waitset' = [waitset EXCEPT ![s] = @ \cup {t}]
    /\ pc' = [pc EXCEPT ![t] = "wait"]
    /\ UNCHANGED <<writer, readers, owner, cursor, blocked, notifyAt, waited>>

Spurious(t) ==
    /\ pc[t] = "wait"
    /\ t \in waitset[blocked[t]]
    /\ waitset' = [waitset EXCEPT ![blocked[t]] = @ \ {t}]
    /\ UNCHANGED <<writer, readers, owner, waiters, pc, cursor, blocked, notifyAt, waited>>

\* Woken: retake the lock, uncount, unlock, start over.
Woken(t) ==
    LET s == blocked[t] IN
    /\ pc[t] = "wait"
    /\ t \notin waitset[s]
    /\ owner[s] = None
    /\ waiters' = [waiters EXCEPT ![s] = @ - 1]
    /\ pc' = [pc EXCEPT ![t] = "acquire"]
    /\ cursor' = [cursor EXCEPT ![t] = 1]
    /\ blocked' = [blocked EXCEPT ![t] = None]
    /\ waited' = [waited EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<writer, readers, owner, waitset, notifyAt>>

StartRelease(t) ==
    /\ pc[t] = "hold"
    /\ pc' = [pc EXCEPT ![t] = "release"]
    /\ cursor' = [cursor EXCEPT ![t] = 1]
    /\ UNCHANGED <<writer, readers, owner, waiters, waitset, blocked, notifyAt, waited>>

\* One shard: lock, release its latches, read the count, unlock.
ReleaseStep(t) ==
    LET list == ShardList(t)
        s == list[cursor[t]] IN
    /\ pc[t] = "release"
    /\ cursor[t] <= Len(list)
    /\ owner[s] = None
    /\ writer' = [g \in Granules |->
          IF ShardOf[g] = s /\ writer[g] = t THEN None ELSE writer[g]]
    /\ readers' = [g \in Granules |->
          IF ShardOf[g] = s THEN readers[g] \ {t} ELSE readers[g]]
    /\ cursor' = [cursor EXCEPT ![t] = @ + 1]
    /\ IF waiters[s] # 0 /\ ~SkipNotify
       THEN /\ notifyAt' = [notifyAt EXCEPT ![t] = s]
            /\ pc' = [pc EXCEPT ![t] = "notify"]
       ELSE /\ pc' = [pc EXCEPT ![t] =
                 IF cursor[t] = Len(list) THEN "idle" ELSE "release"]
            /\ UNCHANGED notifyAt
    /\ UNCHANGED <<owner, waiters, waitset, blocked, waited>>

Notify(t) ==
    LET s == notifyAt[t] IN
    /\ pc[t] = "notify"
    /\ waitset' = [waitset EXCEPT ![s] = {}]
    /\ notifyAt' = [notifyAt EXCEPT ![t] = None]
    /\ pc' = [pc EXCEPT ![t] =
          IF cursor[t] > Len(ShardList(t)) THEN "idle" ELSE "release"]
    /\ UNCHANGED <<writer, readers, owner, waiters, cursor, blocked, waited>>

Next ==
    \E t \in Txns :
        \/ Begin(t) \/ AcquireStep(t) \/ Recheck(t) \/ LateWait(t) \/ Spurious(t)
        \/ Woken(t) \/ StartRelease(t) \/ ReleaseStep(t) \/ Notify(t)

Spec == Init /\ [][Next]_vars

(* ----------------------------- properties ----------------------------- *)

\* Writers exclude everyone, and a held reservation is never stolen.
LatchesExclusive == \A g \in Granules : writer[g] # None => readers[g] = {}
HeldReserved ==
    \A t \in Txns : pc[t] = "hold" =>
        \A g \in GranulesOf(t) :
            IF Mode[t][g] = "X" THEN writer[g] = t ELSE t \in readers[g]

\* A sleeping waiter is blocked on its shard, or a notify of it is pending:
\* no wakeup is lost.
NoStrandedWaiter ==
    \A t \in Txns :
        (pc[t] = "wait" /\ t \in waitset[blocked[t]]) =>
            \/ ~ShardOk(t, blocked[t])
            \/ \E r \in Txns : pc[r] = "notify" /\ notifyAt[r] = blocked[t]

WaitersCounted ==
    \A s \in Shards : waiters[s] = Cardinality({t \in Txns : pc[t] = "wait" /\ blocked[t] = s})

Safe == LatchesExclusive /\ HeldReserved /\ NoStrandedWaiter /\ WaitersCounted

\* Witnesses: an acquisition that waited later holds; t1 and t3 (disjoint
\* shards) hold at once.
NoWaitedWitness == \A t \in Txns : ~(waited[t] /\ pc[t] = "hold")
NoParallelWitness == ~(pc["t1"] = "hold" /\ pc["t3"] = "hold")
=============================================================================
