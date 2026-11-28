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

   Held image streams (2026-11-28, `HoldImages`): a commit that logged only
   undo or redo images used to release its lease, so every such commit took
   a fresh stream (a new log block and image chunk). Now the worker keeps
   the lease and the stream's image chunk stays live, owned by the lease
   ("held"): the next transaction appends to the same block and chunk. The
   stream ends (`images_end`) once its block is half full, after an abort
   with effects, or when a Redo install is deferred: its chunk is retired
   (by the owner, synchronously) and the lease released. A lease dropped
   between transactions (Store drop, another runtime) hands its held chunk
   to the deferred cleanup (`pending`), which other states may then retire.
   Block retirement and recovery are the logging-retirement model's
   (`docs/shisoft/logging-retirement-model/held_streams.py`); this model
   checks the lease side: a retired or handed-off chunk is never appended
   to again, and every held chunk has exactly one owning lease.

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
          HoldPending,   \* control: also keep it while cleanup is still pending
          HoldImages,    \* keep the lease after an image-only commit; its chunk stays held (G1)
          HoldAfterEnd,  \* control: keep the lease after the stream ended (chunk retired)
          HandOffHeld    \* control: hand a held chunk to deferred cleanup but keep the lease

VARIABLES next, lease, bound, phase, effects, region, durable, dirty,
          captured, floor, fresh, forced, txns, captures, crashes, bad,
          pending,          \* names whose undo chunk awaits deferred retirement
          held,             \* names whose image chunk is live and owned by the lease
          retired,          \* names whose image chunk was retired
          entitled, shadow  \* ghosts for FreshOnlyWhenForced

vars == <<next, lease, bound, phase, effects, region, durable, dirty,
          captured, floor, fresh, forced, txns, captures, crashes, bad,
          pending, held, retired, entitled, shadow>>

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
              shared_undo |-> FALSE, append_retired |-> FALSE]
    /\ pending = {}
    /\ held = {}
    /\ retired = {}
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
          /\ UNCHANGED <<next, lease, fresh, bad, pending, held>>
       \/ /\ ~keep
          /\ next <= MaxName
          /\ next' = next + 1
          /\ lease' = [lease EXCEPT ![w] = n]
          /\ fresh' = fresh + 1
          /\ bad' = [bad EXCEPT !.reissue = bad.reissue
                         \/ n \in Names(durable) \/ n \in Names(captured)
                         \/ n \in others \/ n \in dirty]
          \* The bind replaced a held lease with a fresh name (another region,
          \* or uncaptured below the floor): the old stream gets no more
          \* appends, so its held chunk goes to the deferred cleanup.
          /\ pending' = IF lease[w] \in held THEN pending \cup {lease[w]} ELSE pending
          /\ held' = held \ {lease[w]}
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
    /\ UNCHANGED <<durable, dirty, captured, floor, captures, crashes, retired>>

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
            !.shared_undo = bad.shared_undo \/ n \in pending,
            !.append_retired = bad.append_retired \/ n \in retired]
    /\ effects' = [effects EXCEPT ![w] = TRUE]
    /\ UNCHANGED <<next, lease, bound, phase, region, dirty, captured, floor,
                   fresh, forced, txns, captures, crashes, pending, held, retired,
                   entitled, shadow>>

Release(w) ==
    /\ lease' = [lease EXCEPT ![w] = None]
    /\ bound' = [bound EXCEPT ![w] = None]

Keep(w) == UNCHANGED <<lease, bound>>

\* `outcome`: "clean" (no cleanup needed), "done" (cleanup needed and already
\* completed at release, `take_completed_cleanup`), "pending" (deferred),
\* "images" (only images logged; with `HoldImages` the stream continues and
\* its chunk is held, without it the old forced release) or "images_end"
\* (the stream ends: its chunk, held or not, is retired by the owner).
Commit(w, outcome) ==
    /\ phase[w] = "txn"
    \* Cleanup exists only for images the transaction wrote.
    /\ outcome # "clean" => effects[w]
    /\ phase' = [phase EXCEPT ![w] = "idle"]
    /\ LET n == lease[w]
           keep == Hold /\ (outcome = "clean"
                             \/ (outcome = "done" /\ HoldCompleted)
                             \/ (outcome = "pending" /\ HoldPending)
                             \/ (outcome = "images" /\ HoldImages)
                             \/ (outcome = "images_end" /\ HoldAfterEnd))
           \* A stream that ended, or (old design) an image-only commit,
           \* must release: that release is forced, not voluntary.
           forcedRelease == outcome = "pending" \/ outcome = "images_end"
                            \/ (outcome = "images" /\ ~HoldImages)
       IN /\ IF keep THEN Keep(w) ELSE Release(w)
          /\ entitled' = [entitled EXCEPT ![w] = forcedRelease /\ ~keep]
          \* Any other release of a stream with a held chunk hands the chunk
          \* to the deferred cleanup (the runtime ends the stream: what its
          \* retirement leaves is deferred).
          /\ pending' = IF outcome = "pending"
                            \/ (~keep /\ n \in held /\ outcome # "images_end")
                         THEN pending \cup {n} ELSE pending
          /\ held' = CASE outcome = "images" /\ HoldImages -> held \cup {n}
                        [] outcome = "images_end" \/ ~keep -> held \ {n}
                        [] OTHER -> held
          /\ retired' = IF outcome = "images_end" THEN retired \cup {n} ELSE retired
    /\ UNCHANGED <<next, effects, region, durable, dirty, captured, floor,
                   fresh, forced, txns, captures, crashes, bad, shadow>>

\* The worker's lease is dropped between transactions (Store drop, or a
\* transaction on another runtime): a held chunk goes to the deferred
\* cleanup, which any state may retire.
DropLease(w) ==
    /\ phase[w] = "idle"
    /\ lease[w] # None
    /\ LET n == lease[w] IN
       /\ IF HandOffHeld THEN Keep(w) ELSE Release(w)
       /\ pending' = IF n \in held THEN pending \cup {n} ELSE pending
       /\ held' = held \ {n}
    /\ entitled' = [entitled EXCEPT ![w] = TRUE]
    /\ UNCHANGED <<next, phase, effects, region, durable, dirty, captured, floor,
                   fresh, forced, txns, captures, crashes, bad, retired, shadow>>

\* A deferred cleanup retires the name's pending undo chunk.
CleanupDone(n) ==
    /\ n \in pending
    /\ pending' = pending \ {n}
    /\ retired' = retired \cup {n}
    /\ UNCHANGED <<next, lease, bound, phase, effects, region, durable, dirty,
                   captured, floor, fresh, forced, txns, captures, crashes, bad,
                   held, entitled, shadow>>

Abort(w) ==
    /\ phase[w] = "txn"
    /\ phase' = [phase EXCEPT ![w] = "idle"]
    \* An abort with effects ends the stream: its held chunk is no longer
    \* the lease's (Redo retires it, Undo leaves it for recovery); the name
    \* is dirty, so nothing appends to it again.
    /\ IF effects[w]
         THEN /\ dirty' = dirty \cup {lease[w]}
              /\ held' = held \ {lease[w]}
              /\ IF HoldDirty THEN Keep(w) ELSE Release(w)
         ELSE /\ dirty' = dirty
              /\ held' = held
              /\ IF Hold THEN Keep(w) ELSE Release(w)
    /\ entitled' = [entitled EXCEPT ![w] = effects[w]]
    /\ UNCHANGED <<next, effects, region, durable, captured, floor,
                   fresh, forced, txns, captures, crashes, bad, pending, retired, shadow>>

\* Quiescent capture and seal: every assigned lease and physical stream.
Capture ==
    /\ captures < MaxCaptures
    /\ \A w \in Workers : phase[w] = "idle"
    /\ captured' = durable \cup {<<bound[w], lease[w]>> : w \in {x \in Workers : lease[x] # None /\ bound[x] # None}}
    /\ floor' = next
    /\ captures' = captures + 1
    /\ UNCHANGED <<next, lease, bound, phase, effects, region, durable, dirty,
                   fresh, forced, txns, crashes, bad, pending, held, retired, entitled, shadow>>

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
    \* Held chunks become leftovers of the dead process; no lease owns them.
    /\ held' = {}
    /\ UNCHANGED <<region, durable, captured, floor, fresh, forced, txns, captures, bad,
                   pending, retired, shadow>>

Done ==
    /\ txns = MaxTxns
    /\ \A w \in Workers : phase[w] = "idle"
    /\ UNCHANGED vars

Next ==
    \/ \E w \in Workers, r \in Regions : Begin(w, r)
    \/ \E w \in Workers : Effect(w) \/ Abort(w) \/ DropLease(w)
                         \/ \E o \in {"clean", "done", "pending", "images", "images_end"} :
                                Commit(w, o)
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
\* No transaction appends to a stream whose image chunk was retired (by the
\* owner at the stream's end, or by a deferred cleanup).
NoAppendRetired == ~bad.append_retired
\* Every held chunk belongs to exactly one live lease of that name, and is
\* never also awaiting deferred cleanup.
HeldOwned == \A n \in held :
    /\ \E w \in Workers : lease[w] = n
    /\ n \notin pending

Safe == TypeOK /\ Authority /\ ScopeStable /\ NoReissue /\ NoReuseDirty /\ UniqueLease
        /\ NoSharedUndoChunk /\ NoAppendRetired /\ HeldOwned

\* Witness: a held lease continues as Known across a capture.
NoKnownContinuation ==
    ~\E w \in Workers : phase[w] = "txn" /\ effects[w] /\ floor # None
        /\ <<region[w], lease[w]>> \in captured

\* Witness: a held image stream carries a second transaction's images.
NoHeldContinuation ==
    ~\E w \in Workers : phase[w] = "txn" /\ effects[w] /\ lease[w] \in held

\* Witness: a worker writes two transactions into one stream.
NoSharedStream ==
    ~\E w \in Workers : phase[w] = "txn" /\ effects[w] /\ txns >= 2
        /\ <<region[w], lease[w]>> \in durable /\ fresh < txns
=============================================================================
