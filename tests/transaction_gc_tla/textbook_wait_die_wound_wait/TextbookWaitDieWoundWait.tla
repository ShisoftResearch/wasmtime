------------------------ MODULE TextbookWaitDieWoundWait ------------------------
(* Textbook wait-die and wound-wait (Rosenkrantz, Stearns, Lewis 1978) as the
   runtime implements them.

   Contexts are transactional workspaces; several may share a thread (a
   suspended workspace, or another Store on that thread). A context that waits
   blocks its whole thread, so no other context of that thread can run.
   Each context runs MaxTxns transactions in sequence, acquiring exclusive
   locks on Order[c] in order, then commits.

   Timestamps: a transaction's priority is its timestamp; a transaction killed
   by the protocol restarts with its timestamp (KeepTimestamp), so it ages.
   `first` records when the logical transaction first began.

   Conflict rules (requester c, holder h of the next granule):
     wait-die:     older c waits, younger c dies;
     wound-wait:   older c wounds h, unless h began its terminal commit, then
                   c waits; younger c waits.
   A context waits only if it is the only live transaction on its thread;
   otherwise it aborts instead (blocking would stall the thread's other
   transactions, which nobody else can run). This covers a holder on the
   same thread.
   A wound is lazy, like the runtime: the victim loses its locks at once and
   notices at its next conflict, wait or commit, but may take free locks
   meanwhile. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Contexts, Granules, Thread, Order, MaxTxns, MaxClock,
          Policy,          \* "WD" or "WW"
          KeepTimestamp,   \* the fix: restart with the original timestamp
          BothDirections,  \* control: wait-die younger requesters also wait
          WoundCommitting, \* control: wound-wait may wound a committing holder
          SameThreadWait   \* control: wait even when other transactions share the thread

None == 0

\* Contexts 1 and 2 share thread 1; context 3 runs on thread 2. Opposite lock
\* orders on threads 1 and 2 make deadlock possible without the rules.
DefaultThread == <<1, 1, 2>>
DefaultOrder == <<<<1, 2>>, <<2, 1>>, <<2, 1>>>>

VARIABLES pc, k, owner, ts, first, doomed, waitFor, txns, clock, restarted, bad

vars == <<pc, k, owner, ts, first, doomed, waitFor, txns, clock, restarted, bad>>

Init ==
    /\ pc = [c \in Contexts |-> "idle"]
    /\ k = [c \in Contexts |-> 1]
    /\ owner = [g \in Granules |-> None]
    /\ ts = [c \in Contexts |-> 0]
    /\ first = [c \in Contexts |-> 0]
    /\ doomed = [c \in Contexts |-> FALSE]
    /\ waitFor = [c \in Contexts |-> None]
    /\ txns = [c \in Contexts |-> 0]
    /\ clock = 1
    /\ restarted = [c \in Contexts |-> FALSE]
    /\ bad = [wound_commit |-> FALSE, killed_by_younger |-> FALSE]

Older(a, b) == ts[a] < ts[b] \/ (ts[a] = ts[b] /\ a < b)
Blocked(c) == \E d \in Contexts : d # c /\ Thread[d] = Thread[c] /\ pc[d] = "wait"
Live(c) == pc[c] \in {"run", "wait", "commit"}
SoleOnThread(c) == \A d \in Contexts : d # c /\ Thread[d] = Thread[c] => ~Live(d)
ReleaseAll(o, c) == [g \in Granules |-> IF o[g] = c THEN None ELSE o[g]]

Begin(c) ==
    /\ pc[c] = "idle" /\ txns[c] < MaxTxns /\ clock < MaxClock /\ ~Blocked(c)
    /\ ts' = [ts EXCEPT ![c] = clock]
    /\ first' = [first EXCEPT ![c] = clock]
    /\ clock' = clock + 1
    /\ pc' = [pc EXCEPT ![c] = "run"]
    /\ k' = [k EXCEPT ![c] = 1]
    /\ doomed' = [doomed EXCEPT ![c] = FALSE]
    /\ restarted' = [restarted EXCEPT ![c] = FALSE]
    /\ txns' = [txns EXCEPT ![c] = txns[c] + 1]
    /\ UNCHANGED <<owner, waitFor, bad>>

\* Abort and restart the same logical transaction. `killer` is the context
\* whose priority killed it, or None for a self-inflicted abort.
Restart(c, killer, o) ==
    /\ owner' = ReleaseAll(o, c)
    /\ pc' = [pc EXCEPT ![c] = "run"]
    /\ k' = [k EXCEPT ![c] = 1]
    /\ waitFor' = [waitFor EXCEPT ![c] = None]
    /\ doomed' = [doomed EXCEPT ![c] = FALSE]
    /\ restarted' = [restarted EXCEPT ![c] = TRUE]
    /\ IF KeepTimestamp
         THEN UNCHANGED <<ts, clock>>
         ELSE /\ ts' = [ts EXCEPT ![c] = clock]
              /\ clock' = IF clock < MaxClock THEN clock + 1 ELSE clock
    /\ bad' = [bad EXCEPT !.killed_by_younger = bad.killed_by_younger
                 \/ (killer # None /\ first[killer] > first[c])]
    /\ UNCHANGED <<first, txns>>

Wait(c, h) ==
    /\ pc' = [pc EXCEPT ![c] = "wait"]
    /\ waitFor' = [waitFor EXCEPT ![c] = h]
    /\ UNCHANGED <<k, owner, ts, first, doomed, txns, clock, restarted, bad>>

\* Wait, unless the thread runs other transactions: then abort and restart.
WaitOrAbort(c, h) ==
    IF SoleOnThread(c) \/ SameThreadWait THEN Wait(c, h) ELSE Restart(c, None, owner)

\* c (older) wounds h and takes granule g.
Wound(c, h, g) ==
    /\ owner' = [ReleaseAll(owner, h) EXCEPT ![g] = c]
    /\ k' = [k EXCEPT ![c] = k[c] + 1]
    /\ doomed' = [doomed EXCEPT ![h] = TRUE]
    /\ bad' = [bad EXCEPT
         !.wound_commit = bad.wound_commit \/ pc[h] = "commit",
         !.killed_by_younger = bad.killed_by_younger \/ first[c] > first[h]]
    /\ UNCHANGED <<pc, ts, first, waitFor, txns, clock, restarted>>

Acquire(c) ==
    /\ pc[c] = "run" /\ ~Blocked(c) /\ k[c] <= Len(Order[c])
    /\ LET g == Order[c][k[c]]
           h == owner[g]
       IN
       IF h = None \/ h = c
         THEN /\ owner' = [owner EXCEPT ![g] = c]
              /\ k' = [k EXCEPT ![c] = k[c] + 1]
              /\ UNCHANGED <<pc, ts, first, doomed, waitFor, txns, clock, restarted, bad>>
       ELSE IF doomed[c]
         THEN Restart(c, None, owner)                \* the wound is noticed
       ELSE IF Policy = "WD"
         THEN IF Older(c, h) \/ BothDirections THEN WaitOrAbort(c, h) ELSE Restart(c, h, owner)
       ELSE IF Older(c, h)
         THEN IF pc[h] = "commit" /\ ~WoundCommitting THEN WaitOrAbort(c, h) ELSE Wound(c, h, g)
       ELSE WaitOrAbort(c, h)

\* A waiter wakes when its holder released the granule, or when wounded.
Wake(c) ==
    /\ pc[c] = "wait"
    /\ IF doomed[c]
         THEN Restart(c, None, owner)
         ELSE /\ owner[Order[c][k[c]]] # waitFor[c]
              /\ pc' = [pc EXCEPT ![c] = "run"]
              /\ waitFor' = [waitFor EXCEPT ![c] = None]
              /\ UNCHANGED <<k, owner, ts, first, doomed, txns, clock, restarted, bad>>

\* The terminal commit begins (the commit point for wounds).
StartCommit(c) ==
    /\ pc[c] = "run" /\ ~Blocked(c) /\ k[c] > Len(Order[c])
    /\ IF doomed[c]
         THEN Restart(c, None, owner)
         ELSE /\ pc' = [pc EXCEPT ![c] = "commit"]
              /\ UNCHANGED <<k, owner, ts, first, doomed, waitFor, txns, clock, restarted, bad>>

Finish(c) ==
    /\ pc[c] = "commit" /\ ~Blocked(c)
    /\ owner' = ReleaseAll(owner, c)
    /\ pc' = [pc EXCEPT ![c] = "idle"]
    /\ UNCHANGED <<k, ts, first, doomed, waitFor, txns, clock, restarted, bad>>

Done ==
    /\ \A c \in Contexts : pc[c] = "idle" /\ (txns[c] = MaxTxns \/ clock >= MaxClock)
    /\ UNCHANGED vars

Next ==
    \/ \E c \in Contexts : Begin(c) \/ Acquire(c) \/ Wake(c) \/ StartCommit(c) \/ Finish(c)
    \/ Done

Spec == Init /\ [][Next]_vars

\* Waits-for edges: c waits for its holder; a context on a blocked thread waits
\* for the context that blocks it.
Edges == {<<a, b>> \in Contexts \X Contexts :
            \/ (pc[a] = "wait" /\ waitFor[a] = b)
            \/ (a # b /\ Thread[a] = Thread[b] /\ pc[b] = "wait" /\ Live(a))}
RECURSIVE Reach(_, _)
Reach(S, n) == IF n = 0 THEN S
               ELSE Reach(S \cup {y \in Contexts : \E x \in S : <<x, y>> \in Edges}, n - 1)

\* No deadlock: the waits-for graph has no cycle.
NoWaitCycle == ~\E a \in Contexts : a \in Reach({y \in Contexts : <<a, y>> \in Edges},
                                                 Cardinality(Contexts))
\* A holder that began its terminal commit is never wounded.
NoWoundAfterCommitPoint == ~bad.wound_commit
\* A transaction is killed only by one that began before it. With finitely
\* many earlier transactions it is killed finitely often: no starvation.
KilledOnlyByOlder == ~bad.killed_by_younger
\* Each granule has at most one holder, and only live contexts hold locks.
ExclusiveLocks == \A g \in Granules : owner[g] = None \/ Live(owner[g])

Safe == NoWaitCycle /\ NoWoundAfterCommitPoint /\ KilledOnlyByOlder /\ ExclusiveLocks

\* Witness: a restarted transaction reaches its commit point.
NoRestartedCommit == ~\E c \in Contexts : pc[c] = "commit" /\ restarted[c]
\* Witness: some context waits on another thread's holder.
NoCrossThreadWait == ~\E c \in Contexts : pc[c] = "wait" /\ Thread[waitFor[c]] # Thread[c]
=============================================================================
