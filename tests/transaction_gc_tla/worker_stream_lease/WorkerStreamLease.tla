-------------------------- MODULE WorkerStreamLease --------------------------
(* A worker keeps its durable stream lease across transactions.

   Since 1d04f9b5ae every transaction leased a never-reused stream name, so
   each object transaction started its own 512 KiB data chunk. The fix keeps a
   worker's lease after a clean outcome (a commit with nothing to clean up, or
   an abort before any durable effect) and passes it to the next transaction's
   bind, which already implements the stream-birth rules
   (`bind_log_segment_admitted`, `bind_unsealed_log_segment_admitted`):

     Known:          the selected seal captured <<region, name>>; continue it.
     BornUntrimmed:  no seal, or name >= the selected birth floor, and the
                     lease is unbound or bound to this region; keep it.
     otherwise:      rebind to a fresh name.

   An abort after durable effects, or a commit whose cleanup is still pending,
   releases the lease as before, so its stream is never appended to again.
   Undo commits need cleanup (retiring their LinearUndo image chunks). It
   usually completes before the lease is released; the worker then keeps the
   lease (`HoldCompleted`, the Undo fix), because the next undo image opens a
   fresh chunk. Holding while cleanup is pending would let the next
   transaction's images share a chunk the deferred cleanup later retires.

   Volatile: the fresh-name high-water, leases and their bound regions.
   Durable: streams with records (<<region, name>>), the selected seal's
   captured streams and its birth floor. A GC capture runs with every worker
   idle and captures every assigned lease and every physical stream; its floor
   is the high-water. A crash drops every lease; recovery restores the
   high-water above the floor and every observed name. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Workers, Regions, MaxName, MaxTxns, MaxCaptures, MaxCrashes,
          Hold,        \* keep a clean lease for the worker's next transaction (the fix)
          SkipRebind,  \* control: reuse a held lease without binding it
          HoldDirty,   \* control: also keep the lease after an abort with effects
          HoldCompleted, \* keep the lease after a commit whose cleanup completed (the Undo fix)
          HoldPending    \* control: also keep it while cleanup is still pending

VARIABLES next, lease, bound, phase, effects, region, durable, dirty,
          captured, floor, fresh, forced, txns, captures, crashes, bad,
          pending,          \* names whose undo chunk awaits deferred retirement
          entitled, shadow  \* ghosts for FreshOnlyWhenForced

vars == <<next, lease, bound, phase, effects, region, durable, dirty,
          captured, floor, fresh, forced, txns, captures, crashes, bad,
          pending, entitled, shadow>>

None == 0
Names(S) == {p[2] : p \in S}
Max(S) == CHOOSE m \in S : \A s \in S : s <= m
Live == {lease[w] : w \in Workers} \ {None}

Init ==
    /\ next = 1
    /\ lease = [w \in Workers |-> None]
    /\ bound = [w \in Workers |-> None]
    /\ phase = [w \in Workers |-> "idle"]
    /\ effects = [w \in Workers |-> FALSE]
    /\ region = [w \in Workers |-> None]
    /\ durable = {}
    /\ dirty = {}
    /\ captured = {}
    /\ floor = None
    /\ fresh = 0
    /\ forced = 0
    /\ txns = 0
    /\ captures = 0
    /\ crashes = 0
    /\ bad = [authority |-> FALSE, scope |-> FALSE, reissue |-> FALSE, reuse_dirty |-> FALSE,
              shared_undo |-> FALSE]
    /\ pending = {}
    /\ entitled = [w \in Workers |-> TRUE]
    /\ shadow = [w \in Workers |-> None]

\* The runtime's bind decision for a held name n0 in region r.
Usable(w, r) ==
    LET n0 == lease[w] IN
    n0 # None /\
    (<<r, n0>> \in captured
     \/ ((floor = None \/ n0 >= floor) /\ bound[w] \in {None, r}))

Begin(w, r) ==
    /\ phase[w] = "idle"
    /\ txns < MaxTxns
    /\ LET keep == IF SkipRebind THEN lease[w] # None ELSE Usable(w, r)
           n == next
           others == {lease[x] : x \in Workers \ {w}}
       IN
       \/ /\ keep
          /\ UNCHANGED <<next, lease, fresh, bad>>
       \/ /\ ~keep
          /\ next <= MaxName
          /\ next' = next + 1
          /\ lease' = [lease EXCEPT ![w] = n]
          /\ fresh' = fresh + 1
          /\ bad' = [bad EXCEPT !.reissue = bad.reissue
                         \/ n \in Names(durable) \/ n \in Names(captured)
                         \/ n \in others \/ n \in dirty]
    \* Forced: a held lease could not continue here. Without a lease, that is
    \* a start, crash or required release (`entitled`), or another region than
    \* the clean lease the worker gave up voluntarily would have had.
    /\ forced' = forced + (IF IF lease[w] # None THEN ~Usable(w, r)
                                ELSE entitled[w] \/ shadow[w] # r
                             THEN 1 ELSE 0)
    /\ entitled' = [entitled EXCEPT ![w] = FALSE]
    /\ shadow' = [shadow EXCEPT ![w] = r]
    /\ bound' = [bound EXCEPT ![w] = r]
    /\ region' = [region EXCEPT ![w] = r]
    /\ phase' = [phase EXCEPT ![w] = "txn"]
    /\ effects' = [effects EXCEPT ![w] = FALSE]
    /\ txns' = txns + 1
    /\ UNCHANGED <<durable, dirty, captured, floor, captures, crashes, pending>>

\* A durable data, undo or LP record on the worker's stream.
Effect(w) ==
    /\ phase[w] = "txn"
    /\ LET r == region[w]
           n == lease[w]
       IN
       /\ durable' = durable \cup {<<r, n>>}
       /\ bad' = [bad EXCEPT
            !.authority = bad.authority
                \/ ~(<<r, n>> \in captured \/ floor = None \/ n >= floor),
            !.scope = bad.scope
                \/ \E r2 \in Regions \ {r} : <<r2, n>> \in durable \cup captured,
            !.reuse_dirty = bad.reuse_dirty \/ n \in dirty,
            !.shared_undo = bad.shared_undo \/ n \in pending]
    /\ effects' = [effects EXCEPT ![w] = TRUE]
    /\ UNCHANGED <<next, lease, bound, phase, region, dirty, captured, floor,
                   fresh, forced, txns, captures, crashes, pending, entitled, shadow>>

Release(w) ==
    /\ lease' = [lease EXCEPT ![w] = None]
    /\ bound' = [bound EXCEPT ![w] = None]

Keep(w) == UNCHANGED <<lease, bound>>

\* `outcome`: "clean" (no cleanup needed), "done" (cleanup needed and already
\* completed at release, `take_completed_cleanup`), or "pending" (deferred).
Commit(w, outcome) ==
    /\ phase[w] = "txn"
    \* Cleanup exists only for undo images the transaction wrote.
    /\ outcome # "clean" => effects[w]
    /\ phase' = [phase EXCEPT ![w] = "idle"]
    /\ LET keep == Hold /\ (outcome = "clean"
                             \/ (outcome = "done" /\ HoldCompleted)
                             \/ (outcome = "pending" /\ HoldPending))
       IN /\ IF keep THEN Keep(w) ELSE Release(w)
          \* Only pending cleanup forces a release.
          /\ entitled' = [entitled EXCEPT ![w] = outcome = "pending" /\ ~keep]
    /\ pending' = IF outcome = "pending" THEN pending \cup {lease[w]} ELSE pending
    /\ UNCHANGED <<next, effects, region, durable, dirty, captured, floor,
                   fresh, forced, txns, captures, crashes, bad, shadow>>

\* A deferred cleanup retires the name's pending undo chunk.
CleanupDone(n) ==
    /\ n \in pending
    /\ pending' = pending \ {n}
    /\ UNCHANGED <<next, lease, bound, phase, effects, region, durable, dirty,
                   captured, floor, fresh, forced, txns, captures, crashes, bad,
                   entitled, shadow>>

Abort(w) ==
    /\ phase[w] = "txn"
    /\ phase' = [phase EXCEPT ![w] = "idle"]
    /\ IF effects[w]
         THEN /\ dirty' = dirty \cup {lease[w]}
              /\ IF HoldDirty THEN Keep(w) ELSE Release(w)
         ELSE /\ dirty' = dirty
              /\ IF Hold THEN Keep(w) ELSE Release(w)
    /\ entitled' = [entitled EXCEPT ![w] = effects[w]]
    /\ UNCHANGED <<next, effects, region, durable, captured, floor,
                   fresh, forced, txns, captures, crashes, bad, pending, shadow>>

\* Quiescent capture and seal: every assigned lease and physical stream.
Capture ==
    /\ captures < MaxCaptures
    /\ \A w \in Workers : phase[w] = "idle"
    /\ captured' = durable \cup {<<bound[w], lease[w]>> : w \in {x \in Workers : lease[x] # None /\ bound[x] # None}}
    /\ floor' = next
    /\ captures' = captures + 1
    /\ UNCHANGED <<next, lease, bound, phase, effects, region, durable, dirty,
                   fresh, forced, txns, crashes, bad, pending, entitled, shadow>>

Crash ==
    /\ crashes < MaxCrashes
    /\ next' = Max({1, floor} \cup {n + 1 : n \in Names(durable)})
    /\ lease' = [w \in Workers |-> None]
    /\ bound' = [w \in Workers |-> None]
    /\ phase' = [w \in Workers |-> "idle"]
    /\ effects' = [w \in Workers |-> FALSE]
    \* An interrupted transaction's records are rolled back by recovery; the
    \* name stays burned because it has a durable header.
    /\ dirty' = dirty \cup {lease[w] : w \in {x \in Workers : phase[x] = "txn" /\ effects[x]}}
    /\ crashes' = crashes + 1
    /\ entitled' = [w \in Workers |-> TRUE]
    /\ UNCHANGED <<region, durable, captured, floor, fresh, forced, txns, captures, bad,
                   pending, shadow>>

Done ==
    /\ txns = MaxTxns
    /\ \A w \in Workers : phase[w] = "idle"
    /\ UNCHANGED vars

Next ==
    \/ \E w \in Workers, r \in Regions : Begin(w, r)
    \/ \E w \in Workers : Effect(w) \/ Abort(w)
                         \/ \E o \in {"clean", "done", "pending"} : Commit(w, o)
    \/ \E n \in pending : CleanupDone(n)
    \/ Capture
    \/ Crash
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ next \in 1..(MaxName + 1)
    /\ lease \in [Workers -> 0..MaxName]
    /\ phase \in [Workers -> {"idle", "txn"}]

\* Every durable record lands on a name the selected seal captured in that
\* region, or on one born at or above its floor (StreamBirth's writer rule).
Authority == ~bad.authority
\* A stream name belongs to one region.
ScopeStable == ~bad.scope
\* A fresh name never repeats a name with durable or captured history, a live
\* lease, or a stream left dirty by an abort.
NoReissue == ~bad.reissue
\* A stream with an aborted transaction's records gets no later appends.
NoReuseDirty == ~bad.reuse_dirty
\* No transaction writes to a stream whose undo chunk awaits deferred
\* retirement (it would share that chunk).
NoSharedUndoChunk == ~bad.shared_undo
\* No two workers hold the same name.
UniqueLease == \A w1, w2 \in Workers :
    w1 # w2 /\ lease[w1] # None => lease[w1] # lease[w2]
\* Fresh names are taken only when the held lease cannot continue: no lease
\* (start, crash, after a required release), another region, or uncaptured
\* below the floor. Releasing on every transaction (the regression) violates
\* this, as does releasing after an Undo commit whose cleanup already finished.
FreshOnlyWhenForced == fresh <= forced

Safe == TypeOK /\ Authority /\ ScopeStable /\ NoReissue /\ NoReuseDirty /\ UniqueLease
        /\ NoSharedUndoChunk

\* Witness: a held lease continues as Known across a capture.
NoKnownContinuation ==
    ~\E w \in Workers : phase[w] = "txn" /\ effects[w] /\ floor # None
        /\ <<region[w], lease[w]>> \in captured

\* Witness: a worker writes two transactions into one stream.
NoSharedStream ==
    ~\E w \in Workers : phase[w] = "txn" /\ effects[w] /\ txns >= 2
        /\ <<region[w], lease[w]>> \in durable /\ fresh < txns
=============================================================================
