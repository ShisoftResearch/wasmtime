----------------------------- MODULE Owner -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, Boundary, Foreign, Exit, Gate
VARIABLE s
vars == <<s>>
Context == [tx |-> 1, snapshot |-> 1, workspace |-> 0, nonce |-> 1,
    source |-> 1, anchor |-> 1, guard |-> 1, incarnation |-> 1]
ForeignContext == IF Foreign = "none" THEN Context ELSE
    [Context EXCEPT ![Foreign] = @ + 1]
DropsGuard == Boundary \in {"host", "poll", "terminal", "abort", "source"}
Changed(c) == CASE Boundary = "workspace" -> [c EXCEPT !.workspace = @ + 1]
    [] Boundary = "snapshot" -> [c EXCEPT !.snapshot = @ + 1]
    [] Boundary = "transaction" -> [c EXCEPT !.tx = @ + 1]
    [] Boundary = "source" -> [c EXCEPT !.source = @ + 1]
    [] OTHER -> c
Init == s = [phase |-> "adopt", ctx |-> Context, capctx |-> ForeignContext,
    opctx |-> Context, cap |-> FALSE, guard |-> TRUE, active |-> TRUE,
    boundary |-> FALSE, resumed |-> FALSE, reacquired |-> FALSE,
    reclaimed |-> FALSE, generation |-> 1, capgen |-> 1, opgen |-> 1,
    fastOpen |-> TRUE, poisoned |-> FALSE, closed |-> FALSE,
    sampledOpen |-> TRUE, readCount |-> 0, warm |-> FALSE,
    reused |-> FALSE, resumedRead |-> FALSE, rejected |-> FALSE,
    protected |-> TRUE, bound |-> TRUE, admission |-> TRUE,
    borrowed |-> FALSE, childDone |-> FALSE, cleaned |-> FALSE]
Adopt == /\ s.phase = "adopt"
    /\ LET ok == s.capctx = s.ctx \/ Fault = "SkipAdoption"
       IN s' = [s EXCEPT !.phase = "ready", !.cap = ok, !.rejected = ~ok]
(* A synchronous boundary cannot run while split fields/cache are borrowed.
   No callback receives &mut State; the fault deliberately breaks that rule. *)
Invalidate == /\ ~s.boundary
    /\ (s.phase = "ready" \/ (Fault = "ReenterState" /\ s.phase = "bytes"))
    /\ s' = [s EXCEPT !.boundary = TRUE, !.ctx = Changed(s.ctx),
        !.guard = IF DropsGuard THEN FALSE ELSE @,
        !.active = IF Boundary \in {"terminal", "abort"} THEN FALSE ELSE @,
        !.cap = IF Fault = "KeepCapability" THEN @ ELSE FALSE]
Reclaim == /\ s.boundary /\ ~s.guard /\ ~s.reclaimed
    /\ s' = [s EXCEPT !.generation = 2, !.reclaimed = TRUE]
(* The pointer address is intentionally reusable. Actual guard identity and
   logical incarnation are distinct; nonce wrap alone cannot revive an owner. *)
Resume == /\ s.boundary /\ ~s.guard /\ ~s.resumed /\ s.phase = "ready"
    /\ s' = [s EXCEPT !.guard = TRUE, !.active = TRUE, !.resumed = TRUE,
        !.ctx = [s.ctx EXCEPT !.guard = 2, !.incarnation = 2,
            !.nonce = IF Fault = "NonceABA" THEN 1 ELSE 2,
            !.tx = IF Boundary \in {"terminal", "abort"} THEN 2 ELSE @],
        !.cap = IF Fault = "NonceABA" THEN TRUE ELSE @]
Reacquire == /\ s.phase = "ready" /\ ~s.cap /\ s.boundary
    /\ s.guard /\ s.active /\ ~s.reacquired /\ s.fastOpen
    /\ s' = [s EXCEPT !.cap = TRUE, !.capctx = s.ctx,
        !.capgen = s.generation, !.reacquired = TRUE]
CloseAdmission == /\ ~s.closed
    /\ s' = [s EXCEPT !.fastOpen = FALSE, !.closed = TRUE,
        !.poisoned = Gate = "poison"]
Begin == /\ s.phase = "ready" /\ s.cap /\ s.guard /\ s.active /\ s.readCount < 2
    /\ LET open == s.fastOpen /\ ~s.poisoned
           ok == open \/ Fault = "CacheAdmission" \/ Fault = "Poison"
       IN s' = [s EXCEPT !.phase = IF ok THEN "bytes" ELSE "done",
           !.borrowed = ok, !.childDone = FALSE, !.opctx = s.capctx, !.opgen = s.capgen,
           !.sampledOpen = open, !.rejected = @ \/ ~ok]
Decode == /\ s.phase = "bytes"
    /\ s' = [s EXCEPT !.phase = "finish", !.borrowed = FALSE,
        !.warm = TRUE, !.reused = @ \/ s.readCount = 1,
        !.resumedRead = @ \/ (s.reacquired /\ s.resumed /\ s.reclaimed),
        !.readCount = @ + 1,
        !.protected = @ /\ (s.guard /\ s.opgen = s.generation),
        !.bound = @ /\ (s.opctx = s.ctx /\ s.active),
        !.admission = @ /\ s.sampledOpen]
Finish == /\ s.phase = "finish"
    /\ s' = [s EXCEPT !.phase = IF Exit = "ok" THEN "child" ELSE "done",
        !.cap = IF Exit # "ok" /\ Fault # "NoCleanup" THEN FALSE ELSE @,
        !.cleaned = Exit # "ok" /\ Fault # "NoCleanup"]
(* Child resolution can replace a receiver only after the mapped callback and
   post-CC work end. It produces owned bits/identity, not child permission. *)
Child == /\ s.phase = "child"
    /\ s' = [s EXCEPT !.phase = "ready", !.childDone = TRUE]
BadChild == /\ Fault = "ChildWhileBorrowed" /\ s.phase = "bytes"
    /\ s' = [s EXCEPT !.childDone = TRUE]
Next == Adopt \/ Invalidate \/ Reclaim \/ Resume \/ Reacquire
    \/ CloseAdmission \/ Begin \/ Decode \/ Finish \/ Child \/ BadChild
Spec == Init /\ [][Next]_vars
ReadProtected == s.protected
ReadContextBound == s.bound
LiveAdmissionSampled == s.admission
NoChildWithMappedBorrow == ~(s.borrowed /\ s.childDone)
ErrorClearsOwner == (s.phase = "done" /\ Exit # "ok" /\ s.readCount > 0) => ~s.cap /\ ~s.borrowed
NoWarmWitness == ~s.warm
NoReuseWitness == ~s.reused
NoReclaimedResumeWitness == ~s.resumedRead
NoRejectWitness == ~s.rejected
NoCleanupWitness == ~s.cleaned
NoInflightFinishWitness == ~(s.warm /\ s.closed /\ s.sampledOpen)
=============================================================================
