----------------------------- MODULE Borrowed -----------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANTS Fault, Exit
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "idle", slot |-> TRUE, detached |-> FALSE,
    guard |-> TRUE, borrowed |-> FALSE, secondBorrow |-> FALSE,
    mapped |-> FALSE, revision |-> 1, captured |-> 0,
    invalidated |-> FALSE, ok |-> TRUE, restored |-> FALSE,
    escaped |-> FALSE, reads |-> <<>>]
Take == /\ s.phase = "idle" /\ s.slot
    /\ s' = [s EXCEPT !.phase = "taken", !.slot = FALSE,
        !.detached = TRUE, !.captured = s.revision]
Invalidate == /\ ~s.invalidated
    /\ (s.phase \in {"taken","released"} \/
        (Fault = "YieldWhileBorrowed" /\ s.borrowed))
    /\ s' = [s EXCEPT !.revision = @ + 1, !.invalidated = TRUE]
Borrow == /\ s.phase = "taken"
    /\ (s.captured = s.revision \/ Fault = "StaleBorrow")
    /\ s' = [s EXCEPT !.phase = "view", !.borrowed = TRUE]
RejectStale == /\ s.phase = "taken" /\ s.captured # s.revision
    /\ Fault # "StaleBorrow"
    /\ s' = [s EXCEPT !.phase = "done", !.detached = FALSE, !.guard = FALSE]
Map == /\ s.phase = "view"
    /\ s' = [s EXCEPT !.phase = "mapping", !.mapped = TRUE]
Decode == /\ s.phase = "mapping"
    /\ s' = [s EXCEPT !.phase = "decoded",
        !.escaped = Fault = "ReturnMappedPointer",
        !.reads = Append(@,[valid |-> s.guard /\ s.detached /\ s.borrowed
            /\ s.mapped /\ s.captured = s.revision])]
Release == /\ s.phase = "decoded"
    /\ s' = [s EXCEPT !.phase = "released", !.mapped = FALSE, !.borrowed = FALSE]
Fail == /\ Exit \in {"error","trap"}
    /\ s.phase \in {"taken","view","mapping","decoded"}
    /\ s' = [s EXCEPT !.phase = "released", !.ok = FALSE,
        !.mapped = FALSE, !.borrowed = FALSE]
Panic == /\ Exit = "panic" /\ s.phase \in {"taken","view","mapping","decoded"}
    /\ s' = [s EXCEPT !.phase = "done", !.ok = FALSE,
        !.mapped = FALSE, !.borrowed = FALSE, !.detached = FALSE, !.guard = FALSE]
Restore == /\ s.phase = "released" /\ ~s.borrowed /\ ~s.mapped
    /\ LET keep == (s.ok \/ Fault = "RestoreError")
                    /\ (s.captured = s.revision \/ Fault = "RestoreStale")
       IN s' = [s EXCEPT !.phase = "done", !.slot = keep, !.restored = keep,
           !.detached = FALSE, !.guard = keep]
Reenter == /\ Fault = "ReenterDecoder" /\ s.mapped
    /\ s' = [s EXCEPT !.secondBorrow = TRUE]
DropGuard == /\ Fault = "DropGuard" /\ s.borrowed /\ s.guard
    /\ s' = [s EXCEPT !.guard = FALSE]
Next == Take \/ Invalidate \/ Borrow \/ RejectStale \/ Map \/ Decode
    \/ Release \/ Fail \/ Panic \/ Restore \/ Reenter \/ DropGuard
Spec == Init /\ [][Next]_vars
ReadsBorrowed == \A i \in 1..Len(s.reads) : s.reads[i].valid
ExclusiveBorrow == ~s.secondBorrow /\ ~(s.slot /\ s.detached)
NoMappedEscape == ~s.escaped
RestoredFresh == s.restored => s.ok /\ s.captured = s.revision
NoReadWitness == Len(s.reads) = 0
NoRestoreWitness == ~s.restored
NoDiscardWitness == ~(s.phase = "done" /\ ~s.slot /\ ~s.guard)
=============================================================================
