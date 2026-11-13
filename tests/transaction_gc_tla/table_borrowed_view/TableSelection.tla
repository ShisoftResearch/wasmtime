--------------------------- MODULE TableSelection ---------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, MVCC, History, Visible
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "cold", selected |-> 0, kind |-> "none",
    current |-> 2, location |-> 1, pinned |-> 0, cachedLocation |-> 0,
    oldLive |-> TRUE, guard |-> TRUE, owner |-> FALSE,
    permission |-> TRUE, workspace |-> 0, cachedWorkspace |-> 0,
    revision |-> 0, cachedRevision |-> 0, moved |-> FALSE,
    reused |-> FALSE, boundary |-> FALSE, staged |-> FALSE,
    revoked |-> FALSE, dropped |-> FALSE, read |-> FALSE,
    selectionOK |-> TRUE, lifetimeOK |-> TRUE, contextOK |-> TRUE,
    targetPermission |-> FALSE, readAfterMove |-> FALSE]
Expected == IF MVCC /\ History THEN IF Visible THEN 1 ELSE 0 ELSE 2
Select == /\ s.phase = "cold" /\ s.guard /\ s.permission
    /\ LET v == IF Fault = "CurrentForHistory" /\ History THEN s.current
                 ELSE IF Fault = "CurrentForMissing" /\ Expected = 0 THEN s.current
                 ELSE Expected
           k == IF MVCC /\ History /\ v = 1 THEN "owned" ELSE "mapped"
       IN s' = [s EXCEPT !.phase = "warm", !.selected = v,
           !.kind = k, !.owner = k = "owned", !.pinned = s.location,
           !.cachedLocation = s.location, !.cachedWorkspace = s.workspace,
           !.cachedRevision = s.revision]
Move == /\ ~s.moved
    /\ s' = [s EXCEPT !.moved = TRUE, !.location = 2]
Reuse == /\ s.moved /\ ~s.reused
    /\ (~s.guard \/ Fault = "UnprotectedReuse")
    /\ s' = [s EXCEPT !.reused = TRUE, !.oldLive = FALSE]
Stage == /\ ~s.staged
    /\ s' = [s EXCEPT !.staged = TRUE, !.workspace = @ + 1]
Boundary == /\ ~s.boundary
    /\ s' = [s EXCEPT !.boundary = TRUE, !.revision = @ + 1,
        !.guard = FALSE]
Revoke == /\ ~s.revoked
    /\ s' = [s EXCEPT !.revoked = TRUE, !.permission = FALSE]
DropOwner == /\ s.kind = "owned" /\ ~s.dropped /\ Fault = "DropHistoryOwner"
    /\ s' = [s EXCEPT !.dropped = TRUE, !.owner = FALSE]
Read == /\ s.phase = "warm" /\ ~s.read /\ s.selected # 0
    /\ (s.workspace = s.cachedWorkspace \/ Fault = "IgnoreWorkspace")
    /\ ((s.revision = s.cachedRevision /\ s.guard) \/ Fault = "IgnoreBoundary")
    /\ (s.permission \/ Fault = "IgnorePermission")
    /\ LET loc == IF Fault = "RetargetOnMove" THEN s.location ELSE s.cachedLocation
       IN s' = [s EXCEPT !.read = TRUE,
         !.selectionOK = s.selected = Expected,
         !.lifetimeOK = IF s.kind = "owned" THEN s.owner ELSE
             s.guard /\ s.oldLive /\ loc = s.pinned,
         !.contextOK = s.permission /\ s.guard /\
             s.workspace = s.cachedWorkspace /\ s.revision = s.cachedRevision,
         !.targetPermission = Fault = "GrantTarget",
         !.readAfterMove = s.moved]
Next == Select \/ Move \/ Reuse \/ Stage \/ Boundary \/ Revoke \/ DropOwner \/ Read
Spec == Init /\ [][Next]_vars
SelectionCorrect == s.selectionOK
LifetimeCorrect == s.lifetimeOK
ContextCorrect == s.contextOK
ProjectionPermission == ~s.targetPermission
NoReadWitness == ~s.read
NoRelocationReadWitness == ~s.readAfterMove
=============================================================================
