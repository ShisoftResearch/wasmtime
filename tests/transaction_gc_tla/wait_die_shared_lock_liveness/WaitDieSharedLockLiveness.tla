----------------------- MODULE WaitDieSharedLockLiveness -----------------------
(* Liveness of wait-die over shared read / exclusive write locks, as in
   `concurrency/{wait_die,wound_wait,lock_table}.rs` and
   `TransactionState::acquire_granule_authority_waiting`.

   One hot granule. Every context runs one transaction that reads the granule
   (shared lock), then writes it (upgrade to exclusive), then commits: the
   cc-bench `hot-key` increment. Each context runs on its own thread.

   Timestamps are kept across restarts, so a context's timestamp is its
   number: context 1 is the oldest.

   Conflict rule (requester c, mode m, conflicting holders H = the writer,
   plus every other reader when m is a write):
     wait-die:   c dies if some h in H is older, waits if H is non-empty and
                 all of it younger, else is granted.
     wound-wait: c wounds one younger h in H (the victim loses its locks at
                 once and restarts), waits if every h is older, else is
                 granted. One victim per step, as the runtime returns one
                 `AbortOther` per acquisition and retries.
   A waiter sleeps until the next release (any die, wound or commit bumps the
   runtime's release epoch) and then retries the same acquisition.

   `Queued` is the fix: a waiting request also counts against later
   requesters. Under wait-die a requester dies if an older context waits
   for the granule in a conflicting mode (either side writes). *)
EXTENDS Naturals, FiniteSets

CONSTANTS Contexts, Policy, Queued

VARIABLES pc, readers, writer, waiting, woken, diedOnQueue

vars == <<pc, readers, writer, waiting, woken, diedOnQueue>>

None == 0

Init ==
    /\ pc = [c \in Contexts |-> "read"]
    /\ readers = {}
    /\ writer = None
    /\ waiting = [c \in Contexts |-> "none"]
    /\ woken = [c \in Contexts |-> FALSE]
    /\ diedOnQueue = FALSE

Mode(c) == IF pc[c] = "read" THEN "r" ELSE "w"

Holders(c) ==
    ({writer} \ {None, c}) \cup (IF Mode(c) = "w" THEN readers \ {c} ELSE {})

QueuedAgainst(c) ==
    IF Queued
    THEN {d \in Contexts \ {c} :
            waiting[d] # "none" /\ (Mode(c) = "w" \/ waiting[d] = "w")}
    ELSE {}

\* Every release wakes every waiter, as `ReleaseSignal::notify` does.
WakeAllBut(c) ==
    [d \in Contexts |-> IF d = c THEN FALSE
                        ELSE IF waiting[d] # "none" THEN TRUE ELSE woken[d]]

Die(c, onQueue) ==
    /\ readers' = readers \ {c}
    /\ writer' = IF writer = c THEN None ELSE writer
    /\ pc' = [pc EXCEPT ![c] = "read"]
    /\ waiting' = [waiting EXCEPT ![c] = "none"]
    /\ woken' = WakeAllBut(c)
    /\ diedOnQueue' = (diedOnQueue \/ onQueue)

Grant(c) ==
    /\ readers' = readers \cup {c}
    /\ writer' = IF Mode(c) = "w" THEN c ELSE writer
    /\ pc' = [pc EXCEPT ![c] = IF Mode(c) = "r" THEN "write" ELSE "commit"]
    /\ waiting' = [waiting EXCEPT ![c] = "none"]
    /\ woken' = [woken EXCEPT ![c] = FALSE]
    /\ UNCHANGED diedOnQueue

Wait(c) ==
    /\ waiting' = [waiting EXCEPT ![c] = Mode(c)]
    /\ woken' = [woken EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<pc, readers, writer, diedOnQueue>>

Wound(v) ==
    /\ readers' = readers \ {v}
    /\ writer' = IF writer = v THEN None ELSE writer
    /\ pc' = [pc EXCEPT ![v] = "read"]
    /\ waiting' = [waiting EXCEPT ![v] = "none"]
    /\ woken' = WakeAllBut(v)
    /\ UNCHANGED diedOnQueue

\* One acquisition attempt: a first request, or a waiter's retry after a wake.
Acquire(c) ==
    /\ pc[c] \in {"read", "write"}
    /\ waiting[c] = "none" \/ woken[c]
    /\ LET H == Holders(c)
           Q == QueuedAgainst(c)
       IN IF Policy = "WD"
          THEN IF \E h \in H : h < c THEN Die(c, FALSE)
               ELSE IF \E q \in Q : q < c THEN Die(c, TRUE)
               ELSE IF H = {} THEN Grant(c)
               ELSE Wait(c)
          ELSE IF \E h \in H : h > c THEN \E v \in {h \in H : h > c} : Wound(v)
               ELSE IF H = {} THEN Grant(c)
               ELSE Wait(c)

Commit(c) ==
    /\ pc[c] = "commit"
    /\ readers' = readers \ {c}
    /\ writer' = None
    /\ pc' = [pc EXCEPT ![c] = "done"]
    /\ waiting' = [waiting EXCEPT ![c] = "none"]
    /\ woken' = WakeAllBut(c)
    /\ UNCHANGED diedOnQueue

AllDone == \A c \in Contexts : pc[c] = "done"

Next ==
    \/ \E c \in Contexts : Acquire(c) \/ Commit(c)
    \/ AllDone /\ UNCHANGED vars

Spec == Init /\ [][Next]_vars /\ \A c \in Contexts : WF_vars(Acquire(c) \/ Commit(c))

\* ---- Safety ----
TypeOK ==
    /\ pc \in [Contexts -> {"read", "write", "commit", "done"}]
    /\ readers \subseteq Contexts
    /\ writer \in Contexts \cup {None}
    /\ waiting \in [Contexts -> {"none", "r", "w"}]
\* Shared/exclusive compatibility; a writer is also a reader.
LockCompat == writer # None => readers = {writer}
\* Only a context between its read and its commit holds a lock.
HoldersLive == \A c \in readers : pc[c] \in {"write", "commit"}
Safe == TypeOK /\ LockCompat /\ HoldersLive

\* ---- Liveness ----
\* Every context commits: in particular the oldest one is never starved.
Termination == <>AllDone
\* Witness: under the fix, a younger requester does die on a queued request.
NoDieOnQueue == ~diedOnQueue
================================================================================
