---------------------------- MODULE GateProtocol ----------------------------
(* The implemented per-object publication gate protocol (2026-11-28,
   docs/shisoft/2026-11-28-zero-offset-gate.md). WriteSetChain.tla checks the
   per-object gates with a reserving clock and an ordered watermark. This
   module adds what that model leaves out and the implementation relies on:

   - the region-wide gate as an exclusive parent: a commit that births an
     object (or relocates local handles, or changes roots) holds it alone,
     every other chain commit takes per-object gates under a shared hold;
   - the object directory: a reference starts at the object's directory
     source. The MVCC coordinator's commit installs its entries after its
     commit point (Seal) and before it publishes, one object at a time
     (`DirInstall`, `force_complete_mvcc_commit` in
     `vm/libcalls/mvcc_commit.rs`: one `install_committed_mapped_object_publications`
     per durable publication, then `publish_mvcc_record_and_cleanup` ->
     `pending.publish()`), so the directory can name a sealed member whose
     outcome is still pending; Fault "dir-at-publish" restores the earlier
     abstraction (the directory moves at Publish);
   - ordered publication as implemented by the MVCC coordinator: a sealed
     commit publishes (and moves the watermark to its own timestamp) only
     once every smaller reservation is published or aborted;
   - recovery as implemented: the RAM clock is lost and restarts at the
     greatest durable committed timestamp; Rule B drops orphan births (an
     aborted birth no member names);
   - retention and moving GC (`Collect`): with no gate holder (all user
     permits released), re-root a chain at its latest committed member at
     the watermark, drop older members and rewrite committed references and
     the directory to the new root (normalization).

   Faults (each expected to break one invariant): "clock-from-visible"
   (recovery restarts the clock at the old RAM watermark), "unordered-publish"
   (publication does not wait for smaller reservations), "collect-with-holders"
   (GC runs while commits hold gates), "dir-pending" (the directory names a
   birth when it is installed rather than once decided), "birth-shared" (a
   birth takes only per-object gates: breaks BirthAlone, while the chain
   invariants alone, ChainSafety, still hold), "read-current" (a read by
   object identity returns the newest installed member reachable from the
   directory source instead of selecting at the snapshot: matrix finding F3,
   2026-11-28, host reads of durable offset objects under MVCC),
   "read-directory" (a read by identity at the newest snapshot takes the
   directory entry as the visible version without selecting; with
   "read-directory-at-publish" the same reader under the earlier
   abstraction, where it is indistinguishable from a correct one). *)
EXTENDS Naturals, Integers, FiniteSets, TLC
CONSTANTS N, Objects, Shape, Fault, Witness, CrashLimit, CollectLimit
Tx == 1..N
Nodes == 0..N
None == -1
Max(S) == CHOOSE x \in S : \A y \in S : y <= x
a == CHOOSE o \in Objects : TRUE
b == CHOOSE o \in Objects \ {a} : TRUE
c == CHOOSE o \in Objects \ {a, b} : TRUE
\* Shapes. "disjoint" and "overlap" as in WriteSetChain.tla (two objects);
\* "birth" (three objects): t1 births c and writes a (exclusive), t2 writes b
\* and references c, t3 appends to c and references a; "birth-free" is the
\* same with t2 referencing nothing, so it can run beside the birth.
W(t) == CASE Shape = "disjoint" -> IF t = 1 THEN {a} ELSE IF t = 2 THEN {b} ELSE {a, b}
          [] Shape = "overlap"  -> IF t = 2 THEN {a, b} ELSE {a}
          [] Shape \in {"birth", "birth-free"} -> IF t = 1 THEN {a, c} ELSE IF t = 2 THEN {b} ELSE {c}
R(t) == CASE Shape = "disjoint" -> IF t = 1 THEN {b} ELSE IF t = 2 THEN {a} ELSE {}
          [] Shape = "overlap"  -> IF t = 1 THEN {b} ELSE {}
          [] Shape = "birth"    -> IF t = 1 THEN {} ELSE IF t = 2 THEN {c} ELSE {a}
          [] Shape = "birth-free" -> IF t = 3 THEN {a} ELSE {}
Born == IF Shape \in {"birth", "birth-free"} THEN {c} ELSE {}
BirthShared == Fault = "birth-shared"
DirPending == Fault = "dir-pending"
DirAtPublish == Fault \in {"dir-at-publish", "read-directory-at-publish"}
ReadDirectory == Fault \in {"read-directory", "read-directory-at-publish"}
Decided == {"done", "aborted", "rejected"}
Holding == {"prepared", "sealed"}
VARIABLES phase, observed, prev, ref, bodies, next, installed, reserved, clock,
          stamp, watermark, gate, excl, seen, src, horizon, gone0, dropped,
          running, crashes, collects, listed
vars == <<phase, observed, prev, ref, bodies, next, installed, reserved, clock,
          stamp, watermark, gate, excl, seen, src, horizon, gone0, dropped,
          running, crashes, collects, listed>>

LatestAt(o, s) == LET w == {t \in Tx : <<t, o>> \in bodies /\ stamp[t] > 0 /\ stamp[t] <= s}
                  IN IF w = {} THEN 0
                     ELSE CHOOSE t \in w : \A u \in w : stamp[u] <= stamp[t]
LatestCommitted(o) == LatestAt(o, N + N + 2)
RECURSIVE Fwd(_, _, _)
Fwd(o, x, k) == IF k = 0 \/ x = None THEN {} ELSE {x} \cup Fwd(o, next[o][x], k - 1)
RECURSIVE Back(_, _, _)
Back(o, x, k) == IF k = 0 \/ x = 0 THEN {x} ELSE {x} \cup Back(o, prev[x][o], k - 1)
Chain(o, x) == UNION {Fwd(o, y, N + 1) : y \in Back(o, x, N + 1)}
Read(o, x, s) == LET e == {t \in Chain(o, x) : t = 0 \/ (stamp[t] > 0 /\ stamp[t] <= s)}
                 IN IF e = {} THEN None
                    ELSE CHOOSE t \in e : \A u \in e : stamp[u] <= stamp[t]
RECURSIVE TailFrom(_, _, _)
TailFrom(o, x, k) == IF k = 0 \/ next[o][x] = None THEN x ELSE TailFrom(o, next[o][x], k - 1)
Pending(t) == t # 0 /\ phase[t] \notin Decided
RECURSIVE StopBefore(_, _, _)
StopBefore(o, x, k) == IF k = 0 \/ next[o][x] = None \/ Pending(next[o][x]) THEN x
                       ELSE StopBefore(o, next[o][x], k - 1)
\* A written object's tail, under its gate: from the directory source, or the
\* virtual anchor 0 for a birth.
WriteTail(o) == IF src[o] = None THEN 0 ELSE TailFrom(o, src[o], N + 1)
RefTail(o) == StopBefore(o, src[o], N + 1)
\* A commit is exclusive when it births an object (a written object without
\* a directory source): it holds the region-wide gate alone.
Exclusive(t) == ~BirthShared /\ \E o \in W(t) : src[o] = None
FreeFor(t) == IF Exclusive(t)
              THEN excl = 0 /\ \A o \in Objects : gate[o] = 0
              ELSE excl = 0 /\ \A o \in W(t) : gate[o] = 0

Init == /\ phase = [t \in Tx |-> "unused"]
        /\ observed = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ prev = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ ref = [t \in Tx |-> [o \in Objects |-> None]]
        /\ bodies = {} /\ installed = {}
        /\ next = [o \in Objects |-> [n \in Nodes |-> None]]
        /\ reserved = [t \in Tx |-> 0] /\ clock = 0
        /\ stamp = [n \in Nodes |-> 0] /\ watermark = 0
        /\ gate = [o \in Objects |-> 0] /\ excl = 0
        /\ seen = [o \in Objects |-> [v \in 0..0 |-> 0]]
        /\ src = [o \in Objects |-> IF o \in Born THEN None ELSE 0]
        /\ horizon = 0 /\ gone0 = {} /\ dropped = {}
        /\ running = TRUE /\ crashes = 0 /\ collects = 0
        /\ listed = {}

Stage(t) == /\ running /\ phase[t] = "unused"
            /\ phase' = [phase EXCEPT ![t] = "staged"]
            /\ observed' = [observed EXCEPT ![t] = [o \in Objects |-> LatestCommitted(o)]]
            /\ UNCHANGED <<prev, ref, bodies, next, installed, reserved, clock, stamp,
                           watermark, gate, excl, seen, src, horizon, gone0, dropped,
                           running, crashes, collects, listed>>
\* Take the gates (exclusive or per-object), validate the write footprint,
\* choose tails and reference tails, reserve a timestamp. A reference to an
\* object without a directory source fails the commit (an unpublished edge
\* target outside the batch).
Prepare(t) == /\ running /\ phase[t] = "staged" /\ FreeFor(t)
              /\ \A o \in W(t) : observed[t][o] = LatestCommitted(o)
              /\ \A o \in R(t) : src[o] # None
              /\ gate' = [o \in Objects |-> IF o \in W(t) THEN t ELSE gate[o]]
              /\ excl' = IF Exclusive(t) THEN t ELSE excl
              /\ phase' = [phase EXCEPT ![t] = "prepared"]
              /\ prev' = [prev EXCEPT ![t] = [o \in Objects |->
                   IF o \in W(t) THEN WriteTail(o) ELSE 0]]
              /\ ref' = [ref EXCEPT ![t] = [o \in Objects |->
                   IF o \in R(t) THEN RefTail(o) ELSE None]]
              /\ reserved' = [reserved EXCEPT ![t] = clock + 1]
              /\ clock' = clock + 1
              /\ UNCHANGED <<observed, bodies, next, installed, stamp, watermark, seen,
                             src, horizon, gone0, dropped, running, crashes, collects, listed>>
Reject(t) == /\ running /\ phase[t] = "staged" /\ FreeFor(t)
             /\ \/ \E o \in W(t) : observed[t][o] # LatestCommitted(o)
                \/ \E o \in R(t) : src[o] = None
             /\ phase' = [phase EXCEPT ![t] = "rejected"]
             /\ UNCHANGED <<observed, prev, ref, bodies, next, installed, reserved, clock,
                            stamp, watermark, gate, excl, seen, src, horizon, gone0, dropped,
                            running, crashes, collects, listed>>
PersistBody(t, o) ==
    /\ running /\ o \in W(t) /\ gate[o] = t /\ phase[t] = "prepared" /\ <<t, o>> \notin bodies
    /\ bodies' = bodies \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, prev, ref, next, installed, reserved, clock, stamp,
                   watermark, gate, excl, seen, src, horizon, gone0, dropped, running,
                   crashes, collects, listed>>
Install(t, o) ==
    /\ running /\ o \in W(t) /\ gate[o] = t /\ phase[t] = "prepared"
    /\ <<t, o>> \in bodies /\ <<t, o>> \notin installed
    /\ next' = [next EXCEPT ![o][prev[t][o]] = t]
    /\ installed' = installed \cup {<<t, o>>}
    \* "dir-pending": the directory names a birth as soon as it is installed.
    /\ src' = IF DirPending /\ src[o] = None THEN [src EXCEPT ![o] = t] ELSE src
    /\ UNCHANGED <<phase, observed, prev, ref, bodies, reserved, clock, stamp, watermark,
                   gate, excl, seen, horizon, gone0, dropped, running, crashes, collects, listed>>
Seal(t) ==
    /\ running /\ phase[t] = "prepared"
    /\ \A o \in W(t) : <<t, o>> \in installed
    /\ phase' = [phase EXCEPT ![t] = "sealed"]
    /\ stamp' = [stamp EXCEPT ![t] = reserved[t]]
    /\ UNCHANGED <<observed, prev, ref, bodies, next, installed, reserved, clock, watermark,
                   gate, excl, seen, src, horizon, gone0, dropped, running, crashes, collects, listed>>
Release(t) == /\ gate' = [o \in Objects |-> IF gate[o] = t THEN 0 ELSE gate[o]]
              /\ excl' = IF excl = t THEN 0 ELSE excl
\* The directory entry of one written object, after the commit point and
\* before publication, while the commit still holds its gates
\* (`force_complete_mvcc_commit`: the loop over `durable_publications`, each
\* `install_committed_mapped_object_publications` ->
\* `install_committed_transaction_object_directory_entries` for one
\* publication, recorded in `durable_publications_installed`). The member's
\* `CommitRecord` is still pending: it is the MVCC commit's record, decided
\* by `PendingCommitRegistration::publish` (`stage_native_commit_history`
\* registers it as the chain publication's outcome).
DirInstall(t, o) ==
    /\ running /\ ~DirAtPublish /\ phase[t] = "sealed"
    /\ o \in W(t) /\ <<t, o>> \notin listed
    /\ src' = [src EXCEPT ![o] = t]
    /\ listed' = listed \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, prev, ref, bodies, next, installed, reserved, clock,
                   stamp, watermark, gate, excl, seen, horizon, gone0, dropped, running,
                   crashes, collects>>
\* Ordered publication (`lock_for_publication`): every smaller reservation is
\* published or aborted; then the record and the watermark move together.
\* It follows every directory entry of the commit
\* (`publish_mvcc_record_and_cleanup` runs after the install loop); the
\* gates are released after it (the guard lives to the end of the commit).
Publish(t) ==
    /\ running /\ phase[t] = "sealed"
    /\ DirAtPublish \/ \A o \in W(t) : <<t, o>> \in listed
    /\ Fault = "unordered-publish"
       \/ \A u \in Tx : reserved[u] > 0 /\ reserved[u] < stamp[t] => phase[u] \in Decided
    /\ phase' = [phase EXCEPT ![t] = "done"]
    /\ Release(t)
    /\ src' = IF DirAtPublish THEN [o \in Objects |-> IF o \in W(t) THEN t ELSE src[o]]
              ELSE src
    /\ IF stamp[t] > watermark
       THEN /\ watermark' = stamp[t]
            /\ seen' = [o \in Objects |-> [v \in 0..stamp[t] |->
                          IF v <= watermark THEN seen[o][v] ELSE LatestAt(o, v)]]
       ELSE UNCHANGED <<watermark, seen>>
    /\ UNCHANGED <<observed, prev, ref, bodies, next, installed, reserved, clock, stamp,
                   horizon, gone0, dropped, running, crashes, collects, listed>>
\* Rule B's in-process half (`forget_aborted_births`): an aborted birth
\* leaves the registry, so the object can be born again; its durable body is
\* garbage (dropped here, as recovery would).
Abort(t) ==
    /\ running /\ phase[t] = "prepared"
    /\ \A o \in W(t) : <<t, o>> \in bodies => <<t, o>> \in installed
    /\ phase' = [phase EXCEPT ![t] = "aborted"]
    /\ Release(t)
    /\ LET births == {<<t, o>> : o \in {p \in W(t) \cap Born : prev[t][p] = 0 /\ <<t, p>> \in bodies}}
       IN /\ bodies' = bodies \ births
          /\ installed' = installed \ births
          /\ dropped' = dropped \cup births
          /\ next' = [o \in Objects |-> IF <<t, o>> \in births
                                         THEN [next[o] EXCEPT ![0] = None] ELSE next[o]]
    /\ UNCHANGED <<observed, prev, ref, reserved, clock, stamp,
                   watermark, seen, src, horizon, gone0, running, crashes, collects, listed>>
\* Retention / moving GC with exclusive maintenance admission (no user
\* permit, so no gate holder): re-root `o` at L, its latest committed member at
\* the watermark; drop the members before L (and the initial version);
\* rewrite every committed reference to a dropped member, and the
\* directory, to L.
Collect(o) ==
    /\ running /\ collects < CollectLimit
    /\ Fault = "collect-with-holders" \/ \A t \in Tx : phase[t] \notin Holding
    /\ LET L == LatestAt(o, watermark)
           D == {m \in Back(o, L, N + 1) : m # L /\ m # 0}
       IN /\ L # 0 /\ (prev[L][o] # 0 \/ o \notin gone0)
          /\ bodies' = bodies \ {<<m, o>> : m \in D}
          /\ installed' = installed \ {<<m, o>> : m \in D}
          /\ dropped' = dropped \cup {<<m, o>> : m \in D}
          /\ prev' = [prev EXCEPT ![L][o] = 0]
          /\ next' = [next EXCEPT ![o] = [n \in Nodes |->
                IF n = 0 THEN L ELSE IF n \in D THEN None ELSE next[o][n]]]
          /\ ref' = [t \in Tx |-> [p \in Objects |->
                IF p = o /\ phase[t] = "done" /\ (ref[t][o] \in D \/ ref[t][o] = 0)
                THEN L ELSE ref[t][p]]]
          /\ src' = [src EXCEPT ![o] = IF src[o] \in D \/ src[o] = 0 THEN L ELSE src[o]]
          /\ gone0' = gone0 \cup {o}
          /\ horizon' = watermark
          /\ collects' = collects + 1
    /\ UNCHANGED <<phase, observed, reserved, clock, stamp, watermark, gate, excl, seen,
                   running, crashes, listed>>
\* A crash loses forward cells, gates and the RAM clock; bodies, their words
\* and decisions are durable. Recovery rebuilds cells from predecessor words,
\* drops orphan births (Rule B), aborts every undecided transaction, and
\* restarts the clock and the watermark at the greatest durable committed
\* timestamp; the directory names each object's latest committed member.
Repair(o, p, B) == LET s == {t \in Tx : <<t, o>> \in B /\ prev[t][o] = p}
                   IN IF s = {} THEN None ELSE CHOOSE t \in s : TRUE
Crash ==
    /\ running /\ crashes < CrashLimit
    /\ running' = FALSE /\ crashes' = crashes + 1
    /\ next' = [o \in Objects |-> [n \in Nodes |-> None]]
    /\ installed' = {} /\ gate' = [o \in Objects |-> 0] /\ excl' = 0
    /\ listed' = {}
    /\ UNCHANGED <<phase, observed, prev, ref, bodies, reserved, clock, stamp, watermark,
                   seen, src, horizon, gone0, dropped, collects>>
Orphans == {m \in bodies : m[2] \in Born /\ prev[m[1]][m[2]] = 0 /\ stamp[m[1]] = 0
                           /\ ~\E u \in bodies : u[2] = m[2] /\ prev[u[1]][m[2]] = m[1]}
Recover ==
    /\ ~running
    /\ LET B == bodies \ Orphans
           top == Max({stamp[n] : n \in Nodes})
           newest(o) == LET w == {t \in Tx : <<t, o>> \in B /\ stamp[t] > 0}
                        IN IF w = {} THEN (IF o \in Born THEN None ELSE 0)
                           ELSE CHOOSE t \in w : \A u \in w : stamp[u] <= stamp[t]
       IN /\ bodies' = B /\ installed' = B
          /\ dropped' = dropped \cup Orphans
          /\ next' = [o \in Objects |-> [n \in Nodes |-> Repair(o, n, B)]]
          /\ src' = [o \in Objects |-> newest(o)]
          /\ watermark' = Max({top, watermark})
          /\ clock' = IF Fault = "clock-from-visible" THEN watermark ELSE Max({top, watermark})
          /\ seen' = [o \in Objects |-> [v \in 0..Max({top, watermark}) |->
                        IF v <= watermark THEN seen[o][v] ELSE LatestAt(o, v)]]
    /\ phase' = [t \in Tx |-> IF stamp[t] > 0 THEN "done"
                   ELSE IF phase[t] = "unused" THEN "unused" ELSE "aborted"]
    /\ running' = TRUE
    /\ UNCHANGED <<observed, prev, ref, reserved, stamp, gate, excl, horizon, gone0,
                   crashes, collects, listed>>

Next == \/ \E t \in Tx : Stage(t) \/ Prepare(t) \/ Reject(t) \/ Seal(t) \/ Publish(t) \/ Abort(t)
        \/ \E t \in Tx, o \in Objects : PersistBody(t, o) \/ Install(t, o) \/ DirInstall(t, o)
        \/ \E o \in Objects : Collect(o)
        \/ Crash \/ Recover
        \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars

TypeOK == /\ installed \subseteq bodies
          /\ next \in [Objects -> [Nodes -> Nodes \cup {None}]]
          /\ gate \in [Objects -> Nodes] /\ excl \in Nodes
          /\ watermark <= clock \/ ~running
GateExclusive == \A o \in Objects : gate[o] # 0 => o \in W(gate[o]) /\ phase[gate[o]] \in Holding
\* The exclusive owner runs alone.
ExclusiveAlone == excl # 0 => \A u \in Tx : u # excl => phase[u] \notin Holding
\* Births run alone (the exclusive parent).
BirthAlone == \A t \in Tx : (phase[t] \in Holding /\ (\E o \in W(t) : prev[t][o] = 0 /\ o \in Born))
                 => \A u \in Tx : u # t => phase[u] \notin Holding
NoFork == \A o \in Objects, p \in Nodes :
            Cardinality({t \in Tx : <<t, o>> \in bodies /\ prev[t][o] = p}) <= 1
Ancestry == \A t \in Tx, o \in Objects : <<t, o>> \in bodies =>
              prev[t][o] # t /\ (prev[t][o] = 0 \/ <<prev[t][o], o>> \in bodies)
UniqueStamps == \A t, u \in Tx : t # u /\ stamp[t] > 0 /\ stamp[u] > 0 => stamp[t] # stamp[u]
ChainOrder == \A t \in Tx, o \in Objects :
                <<t, o>> \in bodies /\ stamp[t] > 0 /\ prev[t][o] # 0 /\ stamp[prev[t][o]] > 0
                  => stamp[prev[t][o]] < stamp[t]
\* Reads at every retained snapshot (horizon to watermark).
ReadAgreement == running => \A o \in Objects : \A x \in Fwd(o, 0, N + 1), s \in horizon..watermark :
                    Read(o, x, s) = LatestAt(o, s)
SnapshotStable == \A o \in Objects, v \in horizon..watermark : seen[o][v] = LatestAt(o, v)
\* A read by object identity (a host read, or a Wasm read that falls back to
\* the identity) starts at the directory source and must select like a read
\* of any word (`read_durable_object_at_snapshot`). "read-current" returns
\* the newest installed member instead, which may be pending or stamped
\* above the snapshot.
\* "read-directory" trusts the directory entry at the newest snapshot (as if
\* the entry were always the newest published member) and selects only for
\* older snapshots.
IdentityRead(o, s) == CASE Fault = "read-current" -> TailFrom(o, src[o], N + 1)
                        [] ReadDirectory /\ s = watermark -> src[o]
                        [] OTHER -> Read(o, src[o], s)
IdentityReadAgreement == running => \A o \in Objects : src[o] # None =>
                           \A s \in horizon..watermark : IdentityRead(o, s) = LatestAt(o, s)
\* An undecided reservation is above the watermark: the watermark never
\* passes it, and a recovered clock never hands out a passed value again.
PendingAboveWatermark == \A t \in Tx : phase[t] = "prepared" => reserved[t] > watermark
\* A reference names the anchor, a decided member, or a sealed one. With
\* directory entries installed before publication a reference tail can
\* start at a sealed member whose record is still pending
\* (`tail_before_pending` checks successors, not its start). Its commit
\* point is durable: it cannot abort (`Abort` needs "prepared"; the code
\* force-completes or quarantines after the LP) and recovery commits it, so
\* it is as settled as a published member. Under "dir-at-publish" no
\* reference names a sealed member.
Settled(m) == phase[m] \in Decided \/ phase[m] = "sealed"
RefDecided == \A t \in Tx : phase[t] \in {"sealed", "done"} =>
                \A o \in R(t) : ref[t][o] # None /\ (ref[t][o] = 0 \/ Settled(ref[t][o]))
\* A sealed member a commit references publishes before that commit: its
\* reservation is smaller (it was sealed before the referencing commit
\* reserved), so ordered publication makes it visible first.
RefSealedPublishesFirst == \A t \in Tx : phase[t] \in Holding \cup {"done"} =>
                             \A o \in R(t) : ref[t][o] > 0 /\ phase[ref[t][o]] = "sealed"
                               => phase[t] # "done" /\ stamp[ref[t][o]] < reserved[t]
\* A committed reference names a member that still exists (or the initial
\* version of an object never collected).
RefResolvable == \A t \in Tx : stamp[t] > 0 =>
                   \A o \in R(t) : \/ ref[t][o] = 0 /\ o \notin Born /\ o \notin gone0
                                   \/ ref[t][o] > 0 /\ <<ref[t][o], o>> \in bodies
Safety == /\ TypeOK /\ GateExclusive /\ ExclusiveAlone /\ BirthAlone /\ NoFork /\ Ancestry
          /\ UniqueStamps /\ ChainOrder /\ ReadAgreement /\ SnapshotStable
          /\ IdentityReadAgreement /\ PendingAboveWatermark /\ RefDecided /\ RefResolvable
          /\ RefSealedPublishesFirst
\* Without the exclusive parent (fault birth-shared), births need not run
\* alone; the chain invariants are checked on their own.
ChainSafety == /\ TypeOK /\ GateExclusive /\ NoFork /\ Ancestry /\ UniqueStamps /\ ChainOrder
               /\ ReadAgreement /\ SnapshotStable /\ IdentityReadAgreement
               /\ PendingAboveWatermark /\ RefDecided /\ RefResolvable /\ RefSealedPublishesFirst

\* Witnesses (expected to be reachable: their negation is violated).
Concurrent == \E t, u \in Tx : t # u /\ phase[t] = "prepared" /\ phase[u] = "prepared"
OutOfOrderSeal == \E t, u \in Tx : phase[t] = "prepared" /\ phase[u] = "sealed"
                    /\ 0 < reserved[t] /\ reserved[t] < stamp[u]
Collected == running /\ \E t \in Tx : stamp[t] > 0 /\ \E o \in R(t) : o \in gone0 /\ ref[t][o] > 0
RuleB == running /\ \E m \in dropped : m[2] \in Born /\ stamp[m[1]] = 0
\* A reference tail starts at a sealed, unpublished member (the directory
\* entry installed before publication): reachable unless "dir-at-publish".
RefSealed == \E t \in Tx : phase[t] \in Holding /\ \E o \in R(t) :
               ref[t][o] > 0 /\ phase[ref[t][o]] = "sealed"
RecoveredAboveGap == running /\ crashes > 0 /\ \E t, u \in Tx :
                       phase[t] = "aborted" /\ reserved[t] > 0 /\ stamp[u] > reserved[t]
Target == CASE Witness = "concurrent" -> Concurrent
            [] Witness = "out-of-order-seal" -> OutOfOrderSeal
            [] Witness = "collected" -> Collected
            [] Witness = "rule-b" -> RuleB
            [] Witness = "recovered-above-gap" -> RecoveredAboveGap
            [] Witness = "ref-sealed" -> RefSealed
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
