------------------------------ MODULE UserPermitStripes ------------------------------
(***************************************************************************)
(* User transaction permits counted on per-thread stripes                  *)
(* (crates/wasmtime/src/runtime/transaction/region_runtime/user_permits.rs). *)
(*                                                                         *)
(* A user enters lock-free when the admission mirror is open and a         *)
(* compare-exchange on its own stripe finds CLOSED clear; otherwise it     *)
(* takes gc_state and enters under it. A gc_state holder that needs an     *)
(* exact count freezes every stripe (fetch-or CLOSED, one stripe per step) *)
(* and sums the counts. Closing the mirror freezes first. gc_state's       *)
(* release thaws the stripes (one per step, still under the lock) only     *)
(* while the mirror is open.                                               *)
(*                                                                         *)
(* Actors: users (each mapped to a stripe), one GC that begins and ends    *)
(* exclusive collection, and one quiescent holder (attach/restore-style:   *)
(* freeze, require zero, act under the lock, release).                     *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Users, Stripes,
          \* Negative controls; all FALSE in the safe configuration.
          CountWithoutFreeze,  \* sum the stripes without setting CLOSED
          ThawAlways,          \* thaw on release even with the mirror closed
          EnterIgnoresClosed   \* lock-free entry does not check CLOSED

\* Two users share the first stripe; the third has the second.
StripeOf == [u \in Users |-> IF u = "u3" THEN "s2" ELSE "s1"]
ASSUME Users = {"u1", "u2", "u3"} /\ Stripes = {"s1", "s2"}

None == "none"
Actors == Users \cup {"gc", "q"}

VARIABLES
    count,      \* stripe -> permits counted on it
    closed,     \* stripe -> CLOSED bit
    frozen,     \* the `frozen` flag, written only under gc_state
    mirror,     \* user_admission_open
    gcActive,   \* canonical gc_active (admission closed while TRUE)
    lock,       \* gc_state holder
    upc,        \* user program counter
    gpc, qpc,   \* GC and quiescent-holder program counters
    idx, sum,   \* actor -> freeze/thaw cursor and running sum
    thawing,    \* actor -> releasing (thaw in progress)
    after,      \* actor -> pc to continue at after release
    gcDone,     \* a GC has completed (history)
    fastAfterGc \* a lock-free entry happened after a completed GC (history)

vars == <<count, closed, frozen, mirror, gcActive, lock, upc, gpc, qpc,
          idx, sum, thawing, after, gcDone, fastAfterGc>>

StripeSeq == CHOOSE f \in [1..Cardinality(Stripes) -> Stripes] :
                 \A s \in Stripes : \E i \in DOMAIN f : f[i] = s
N == Cardinality(Stripes)

Holding(u) == upc[u] \in {"holding", "lockedHolding"}
Holders == {u \in Users : Holding(u)}

Init ==
    /\ count = [s \in Stripes |-> 0]
    /\ closed = [s \in Stripes |-> FALSE]
    /\ frozen = FALSE
    /\ mirror = TRUE
    /\ gcActive = FALSE
    /\ lock = None
    /\ upc = [u \in Users |-> "idle"]
    /\ gpc = "idle"
    /\ qpc = "idle"
    /\ idx = [a \in Actors |-> 1]
    /\ sum = [a \in Actors |-> 0]
    /\ thawing = [a \in Actors |-> FALSE]
    /\ after = [a \in Actors |-> "idle"]
    /\ gcDone = FALSE
    /\ fastAfterGc = FALSE

(* ---------- shared steps: freeze and release (under gc_state) ---------- *)

\* One stripe of a freeze; returns the new running sum.
FreezeStep(a) ==
    LET s == StripeSeq[idx[a]] IN
    /\ closed' = IF CountWithoutFreeze THEN closed ELSE [closed EXCEPT ![s] = TRUE]
    /\ sum' = [sum EXCEPT ![a] = @ + count[s]]
    /\ idx' = [idx EXCEPT ![a] = @ + 1]

\* Begin releasing gc_state: thaw if the mirror is open and stripes frozen.
BeginRelease(a, next) ==
    /\ after' = [after EXCEPT ![a] = next]
    /\ IF (mirror \/ ThawAlways) /\ frozen
       THEN /\ frozen' = FALSE
            /\ thawing' = [thawing EXCEPT ![a] = TRUE]
            /\ idx' = [idx EXCEPT ![a] = 1]
            /\ UNCHANGED lock
       ELSE /\ lock' = None
            /\ UNCHANGED <<frozen, thawing, idx>>

ThawStep(a) ==
    /\ thawing[a]
    /\ IF idx[a] <= N
       THEN /\ closed' = [closed EXCEPT ![StripeSeq[idx[a]]] = FALSE]
            /\ idx' = [idx EXCEPT ![a] = @ + 1]
            /\ UNCHANGED <<lock, thawing>>
       ELSE /\ lock' = None
            /\ thawing' = [thawing EXCEPT ![a] = FALSE]
            /\ UNCHANGED <<closed, idx>>

(* ------------------------------- users -------------------------------- *)

UserStart(u) ==
    /\ upc[u] = "idle"
    /\ upc' = [upc EXCEPT ![u] = IF mirror THEN "fast" ELSE "slow"]
    /\ UNCHANGED <<count, closed, frozen, mirror, gcActive, lock, gpc, qpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

\* try_enter: one compare-exchange on the user's own stripe.
UserTryEnter(u) ==
    LET s == StripeOf[u] IN
    /\ upc[u] = "fast"
    /\ IF ~closed[s] \/ EnterIgnoresClosed
       THEN /\ count' = [count EXCEPT ![s] = @ + 1]
            /\ upc' = [upc EXCEPT ![u] = "holding"]
            /\ fastAfterGc' = (fastAfterGc \/ gcDone)
       ELSE /\ upc' = [upc EXCEPT ![u] = "slow"]
            /\ UNCHANGED <<count, fastAfterGc>>
    /\ UNCHANGED <<closed, frozen, mirror, gcActive, lock, gpc, qpc,
                   idx, sum, thawing, after, gcDone>>

UserLock(u) ==
    /\ upc[u] = "slow"
    /\ lock = None
    /\ lock' = u
    /\ upc' = [upc EXCEPT ![u] = "locked"]
    /\ UNCHANGED <<count, closed, frozen, mirror, gcActive, gpc, qpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

\* Canonical admission under gc_state, then enter_locked (keeps CLOSED).
UserLockedEnter(u) ==
    LET s == StripeOf[u] IN
    /\ upc[u] = "locked"
    /\ IF ~gcActive
       THEN /\ count' = [count EXCEPT ![s] = @ + 1]
            /\ upc' = [upc EXCEPT ![u] = "lockedHolding"]
            /\ BeginRelease(u, "holding")
       ELSE /\ upc' = [upc EXCEPT ![u] = "lockedFailed"]
            /\ BeginRelease(u, "idle")
            /\ UNCHANGED count
    /\ UNCHANGED <<mirror, gcActive, gpc, qpc, sum, gcDone, fastAfterGc>>
    /\ UNCHANGED closed

UserThaw(u) ==
    /\ upc[u] \in {"lockedHolding", "lockedFailed"}
    /\ ThawStep(u)
    /\ UNCHANGED <<count, frozen, mirror, gcActive, upc, gpc, qpc, sum, after,
                   gcDone, fastAfterGc>>

UserReleased(u) ==
    /\ upc[u] \in {"lockedHolding", "lockedFailed"}
    /\ lock # u
    /\ upc' = [upc EXCEPT ![u] = after[u]]
    /\ UNCHANGED <<count, closed, frozen, mirror, gcActive, lock, gpc, qpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

UserExit(u) ==
    /\ upc[u] = "holding"
    /\ count' = [count EXCEPT ![StripeOf[u]] = @ - 1]
    /\ upc' = [upc EXCEPT ![u] = "idle"]
    /\ UNCHANGED <<closed, frozen, mirror, gcActive, lock, gpc, qpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

(* -------------------------------- GC ---------------------------------- *)

GcLock ==
    /\ gpc = "idle"
    /\ lock = None
    /\ lock' = "gc"
    /\ gpc' = "count"
    /\ frozen' = ~CountWithoutFreeze
    /\ idx' = [idx EXCEPT !["gc"] = 1]
    /\ sum' = [sum EXCEPT !["gc"] = 0]
    /\ UNCHANGED <<count, closed, mirror, gcActive, upc, qpc, thawing, after,
                   gcDone, fastAfterGc>>

\* begin_persistent_gc: user_commits() == 0 (a freeze), then close.
GcCount ==
    /\ gpc = "count"
    /\ IF idx["gc"] <= N
       THEN /\ FreezeStep("gc")
            /\ UNCHANGED <<frozen, lock, gpc, thawing, after>>
       ELSE IF sum["gc"] = 0
            THEN /\ gpc' = "close"
                 /\ UNCHANGED <<closed, frozen, lock, idx, sum, thawing, after>>
            ELSE /\ gpc' = "releasing"
                 /\ BeginRelease("gc", "idle")
                 /\ UNCHANGED <<closed, sum>>
    /\ UNCHANGED <<count, mirror, gcActive, upc, qpc, gcDone, fastAfterGc>>

\* close_user_admission_fast: freeze (stripes are already frozen unless a
\* control skipped it), then close the mirror; then gc_active.
GcClose ==
    /\ gpc = "close"
    /\ closed' = [s \in Stripes |-> TRUE]
    /\ frozen' = TRUE
    /\ mirror' = FALSE
    /\ gcActive' = TRUE
    /\ gpc' = "closed"
    /\ UNCHANGED <<count, lock, upc, qpc, idx, sum, thawing, after, gcDone,
                   fastAfterGc>>

\* Release gc_state with the mirror closed: no thaw.
GcBeginActive ==
    /\ gpc = "closed"
    /\ gpc' = "releasing"
    /\ BeginRelease("gc", "active")
    /\ UNCHANGED <<count, closed, mirror, gcActive, upc, qpc, sum, gcDone,
                   fastAfterGc>>

GcEndLock ==
    /\ gpc = "active"
    /\ lock = None
    /\ lock' = "gc"
    /\ gcActive' = FALSE
    /\ mirror' = TRUE                \* publish_user_admission_fast
    /\ gcDone' = TRUE
    /\ gpc' = "ending"
    /\ UNCHANGED <<count, closed, frozen, upc, qpc, idx, sum, thawing, after,
                   fastAfterGc>>

GcEndRelease ==
    /\ gpc = "ending"
    /\ lock = "gc"
    /\ ~thawing["gc"]
    /\ gpc' = "releasing"
    /\ BeginRelease("gc", "idle")
    /\ UNCHANGED <<count, closed, mirror, gcActive, upc, qpc, sum, gcDone,
                   fastAfterGc>>

GcThaw ==
    /\ gpc = "releasing"
    /\ ThawStep("gc")
    /\ UNCHANGED <<count, frozen, mirror, gcActive, upc, gpc, qpc, sum, after,
                   gcDone, fastAfterGc>>

GcReleased ==
    /\ gpc = "releasing"
    /\ lock # "gc"
    /\ gpc' = after["gc"]
    /\ UNCHANGED <<count, closed, frozen, mirror, gcActive, lock, upc, qpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

(* ------------------- quiescent holder (attach etc.) ------------------- *)

QLock ==
    /\ qpc = "idle"
    /\ lock = None
    /\ lock' = "q"
    /\ qpc' = "count"
    /\ frozen' = ~CountWithoutFreeze
    /\ idx' = [idx EXCEPT !["q"] = 1]
    /\ sum' = [sum EXCEPT !["q"] = 0]
    /\ UNCHANGED <<count, closed, mirror, gcActive, upc, gpc, thawing, after,
                   gcDone, fastAfterGc>>

QCount ==
    /\ qpc = "count"
    /\ IF idx["q"] <= N
       THEN /\ FreezeStep("q")
            /\ UNCHANGED <<frozen, lock, qpc, thawing, after>>
       ELSE /\ qpc' = IF sum["q"] = 0 THEN "critical" ELSE "releasing"
            /\ IF sum["q"] = 0
               THEN UNCHANGED <<frozen, lock, thawing, after, idx>>
               ELSE BeginRelease("q", "idle")
            /\ UNCHANGED <<closed, sum>>
    /\ UNCHANGED <<count, mirror, gcActive, upc, gpc, gcDone, fastAfterGc>>

\* The quiescent action itself, then release (thaws: the mirror is open).
QAct ==
    /\ qpc = "critical"
    /\ qpc' = "releasing"
    /\ BeginRelease("q", "idle")
    /\ UNCHANGED <<count, closed, mirror, gcActive, upc, gpc, sum, gcDone,
                   fastAfterGc>>

QThaw ==
    /\ qpc = "releasing"
    /\ ThawStep("q")
    /\ UNCHANGED <<count, frozen, mirror, gcActive, upc, gpc, qpc, sum, after,
                   gcDone, fastAfterGc>>

QReleased ==
    /\ qpc = "releasing"
    /\ lock # "q"
    /\ qpc' = "idle"
    /\ UNCHANGED <<count, closed, frozen, mirror, gcActive, lock, upc, gpc,
                   idx, sum, thawing, after, gcDone, fastAfterGc>>

Next ==
    \/ \E u \in Users :
          \/ UserStart(u) \/ UserTryEnter(u) \/ UserLock(u)
          \/ UserLockedEnter(u) \/ UserThaw(u) \/ UserReleased(u) \/ UserExit(u)
    \/ GcLock \/ GcCount \/ GcClose \/ GcBeginActive \/ GcEndLock \/ GcEndRelease \/ GcThaw \/ GcReleased
    \/ QLock \/ QCount \/ QAct \/ QThaw \/ QReleased

Spec == Init /\ [][Next]_vars

(* ----------------------------- properties ----------------------------- *)

TypeOK ==
    /\ count \in [Stripes -> 0..Cardinality(Users)]
    /\ closed \in [Stripes -> BOOLEAN]
    /\ lock \in Actors \cup {None}

\* Every counted permit is held by a user on that stripe.
CountsExact ==
    \A s \in Stripes : count[s] = Cardinality({u \in Holders : StripeOf[u] = s})

\* Exclusive GC and a quiescent holder's action see no user permit.
GcExcludesUsers == gpc = "active" => Holders = {}
QuiescentExcludesUsers == qpc = "critical" => Holders = {}

\* With gc_state free: an open stripe implies an open mirror, and an open
\* mirror implies canonical admission.
MirrorCoversStripes ==
    lock = None => /\ (\E s \in Stripes : ~closed[s]) => mirror
                   /\ mirror => ~gcActive

Safe == /\ TypeOK /\ CountsExact /\ GcExcludesUsers /\ QuiescentExcludesUsers
        /\ MirrorCoversStripes

\* Reachability witnesses (each must be violated).
NoGcWitness == gpc # "active"
NoQuiescentWitness == qpc # "critical"
NoFastAfterGcWitness == ~fastAfterGc
NoLockedEntryWitness == \A u \in Users : upc[u] # "lockedHolding"
=============================================================================
