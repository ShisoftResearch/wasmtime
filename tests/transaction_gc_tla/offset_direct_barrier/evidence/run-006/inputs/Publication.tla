--------------------------- MODULE Publication ---------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, Visibility, Trace, Memo, Outcome
VARIABLES s, seen
vars == <<s, seen>>
Readers == 1..2
Objects == 1..2
Active == {r \in Readers : s.pc[r] \notin {"idle", "done"}}
Initial == [o \in Objects |-> FALSE]
Value(o, v) == o * 10 + v
Expected(r) == IF Visibility = "mvcc" THEN s.snap[r] ELSE s.visible
Init == s = [writer |-> "idle", status |-> "pending", durable |-> "none",
    initialized |-> Initial, links |-> [o \in Objects |-> 1], visible |-> 1,
    epoch |-> 2, changed |-> FALSE, oldBody |-> TRUE, eActive |-> Trace,
    tx |-> [r \in Readers |-> FALSE], segment |-> [r \in Readers |-> FALSE],
    snap |-> [r \in Readers |-> 1], pc |-> [r \in Readers |-> "idle"],
    cap |-> [r \in Readers |-> 1], selected |-> [r \in Readers |-> 0],
    saved |-> [r \in Readers |-> 0], memo |-> [r \in Readers |-> 0],
    usingMemo |-> [r \in Readers |-> FALSE], reads |-> [r \in Readers |-> 0],
    returned |-> 0, attempts |-> 0, fallback |-> FALSE, refreshed |-> FALSE, recert |-> FALSE,
    warmMemo |-> FALSE, atomicObserved |-> FALSE, reclaimed |-> FALSE,
    memorySafe |-> TRUE, publicationSafe |-> TRUE, resultSafe |-> TRUE,
    snapshotSafe |-> TRUE, crash |-> FALSE, recovery |-> FALSE,
    observedDecision |-> [r \in Readers |-> "pending"],
    decisionObserved |-> FALSE, recoveredRead |-> FALSE, eRead |-> FALSE,
    historicalRead |-> FALSE]
    /\ seen = [r \in Readers |-> {}]
BeginWrite == /\ s.writer = "idle" /\ ~s.recovery
    /\ s' = [s EXCEPT !.writer = "prepare", !.epoch = @ + 1]
Initialize(o) == /\ s.writer = "prepare" /\ ~s.initialized[o]
    /\ s' = [s EXCEPT !.initialized[o] = TRUE]
Link(o) == /\ s.writer = "prepare" /\ s.links[o] = 1
    /\ (s.initialized[o] \/ Fault = "EarlyLink")
    /\ s' = [s EXCEPT !.links[o] = 2]
FlushData == /\ s.writer = "prepare" /\ \A o \in Objects : s.initialized[o]
    /\ s' = [s EXCEPT !.writer = "data"]
PersistDecision == /\ s.writer = "data"
    /\ s' = [s EXCEPT !.writer = "decision", !.durable = Outcome]
TerminalRelease == /\ s.writer = "decision"
    /\ ((\A o \in Objects : s.links[o] = 2) \/ Fault = "CommitBeforeLinks")
    /\ s' = [s EXCEPT !.writer = "terminal", !.status = Outcome]
FinishWrite == /\ s.writer = "terminal"
    /\ s' = [s EXCEPT !.writer = "done", !.epoch = @ + 1,
        !.visible = IF Outcome = "committed" THEN 2 ELSE 1]
BeginTx(r) == /\ ~s.tx[r] /\ s.pc[r] \in {"idle", "done"}
    /\ s.reads[r] < 2 /\ ~s.recovery /\ s.epoch % 2 = 0
    /\ s' = [s EXCEPT !.tx[r] = TRUE, !.segment[r] = TRUE, !.pc[r] = "idle",
        !.snap[r] = s.visible, !.saved[r] = s.epoch,
        !.memo[r] = IF Fault = "KeepMemo" THEN @ ELSE 0]
BeginRead(r) == /\ s.tx[r] /\ s.segment[r] /\ s.pc[r] = "idle" /\ s.attempts < 2
    /\ ~s.recovery
    /\ LET cached == Memo /\ s.memo[r] # 0
       IN s' = [s EXCEPT !.pc[r] = IF cached THEN "decode" ELSE "forward", !.attempts = @ + 1,
           !.selected[r] = IF cached THEN s.memo[r] ELSE 0,
           !.usingMemo[r] = cached]
(* One atomic forward step, two objects and two versions. The returned offset
   can precede terminal outcome. Observe the publication descriptor directly,
   never a mutex/registry operation. Acquire visibility is an SC abstraction. *)
Forward(r) == /\ s.pc[r] = "forward"
    /\ s' = [s EXCEPT !.pc[r] = "bounds", !.selected[r] = s.links[r],
        !.atomicObserved = TRUE]
Decision(r) == /\ s.pc[r] = "decision"
    /\ LET terminal == IF Fault = "IgnoreDecision" THEN "committed" ELSE s.status
           selected == IF s.selected[r] = 2 /\ terminal = "committed"
                           /\ (Visibility = "single" \/ s.snap[r] = 2)
                       THEN 2 ELSE 1
       IN s' = [s EXCEPT !.pc[r] = "decode", !.selected[r] = selected,
           !.memorySafe = @ /\ s.selected[r] <= s.cap[r]
                 /\ (s.selected[r] = 1 \/ s.initialized[r]),
           !.observedDecision[r] = terminal, !.decisionObserved = TRUE]
Bounds(r) == /\ s.pc[r] = "bounds"
    /\ s' = [s EXCEPT !.pc[r] = IF s.selected[r] > s.cap[r] /\ Fault # "SkipBounds"
                                               THEN "refresh" ELSE "decision"]
Refresh(r) == /\ s.pc[r] = "refresh"
    /\ s' = [s EXCEPT !.cap[r] = 2, !.pc[r] = "forward", !.selected[r] = 0,
        !.memo[r] = 0, !.refreshed = TRUE]
Decode(r) == /\ s.pc[r] = "decode"
    /\ s' = [s EXCEPT !.pc[r] = "post",
        !.memorySafe = @ /\ s.selected[r] <= s.cap[r]
            /\ (IF s.selected[r] = 1 THEN s.oldBody ELSE s.initialized[r]),
        !.publicationSafe = @ /\ (s.selected[r] # 2 \/ s.status = "committed")]
(* Result validation audits the independently selected physical version against
   canonical visibility. No audit predicate enables any implementation step. *)
Accept(r, capture) == [s EXCEPT !.pc[r] = "idle", !.reads[r] = @ + 1,
    !.returned = @ + 1, !.memo[r] = IF Memo THEN s.selected[r] ELSE 0,
    !.resultSafe = @ /\ (s.selected[r] \in seen[r] \/ s.selected[r] = Expected(r)),
    !.snapshotSafe = @ /\ (Visibility # "mvcc" \/ s.selected[r] = s.snap[r]),
    !.recert = @ \/ capture, !.warmMemo = @ \/ s.usingMemo[r],
    !.historicalRead = @ \/ (Visibility = "mvcc" /\ s.snap[r] = 1 /\ s.visible = 2),
    !.recoveredRead = @ \/ s.crash]
Post(r) == /\ s.pc[r] = "post"
    /\ IF Visibility = "mvcc" \/ (s.saved[r] = s.epoch /\ s.epoch % 2 = 0)
              \/ Fault = "NoPost"
       THEN s' = Accept(r, FALSE)
       ELSE s' = [s EXCEPT !.pc[r] = "canonical"]
Canonical(r) == /\ s.pc[r] = "canonical" /\ s.epoch % 2 = 0
    /\ LET expected == IF Fault = "WrongExpected" THEN s.visible ELSE s.selected[r]
           eligible == expected = s.visible
       IN IF eligible THEN
           s' = [Accept(r, TRUE) EXCEPT !.saved[r] = s.epoch + 2, !.epoch = s.epoch + 2]
          ELSE s' = [s EXCEPT !.pc[r] = "forward", !.memo[r] = 0,
              !.selected[r] = 0, !.fallback = TRUE, !.usingMemo[r] = FALSE]
EndTx(r) == /\ s.tx[r] /\ s.pc[r] = "idle" /\ s.reads[r] > 0
    /\ s' = [s EXCEPT !.tx[r] = FALSE, !.segment[r] = FALSE, !.pc[r] = "done",
        !.memo[r] = IF Fault = "KeepMemo" THEN @ ELSE 0]
Handoff(r) == /\ s.tx[r] /\ s.segment[r] /\ s.pc[r] = "idle"
    /\ s' = [s EXCEPT !.segment[r] = FALSE,
        !.memo[r] = IF Fault = "KeepSegmentMemo" THEN @ ELSE 0]
Resume(r) == /\ s.tx[r] /\ ~s.segment[r] /\ s.pc[r] = "idle" /\ ~s.recovery
    /\ s' = [s EXCEPT !.segment[r] = TRUE]
Unrelated == /\ ~s.changed /\ s.epoch % 2 = 0 /\ ~s.recovery
    /\ s' = [s EXCEPT !.changed = TRUE, !.epoch = @ + 2]
FinishE == /\ s.eActive
    /\ s' = [s EXCEPT !.eActive = FALSE]
TraceRead == /\ s.eActive /\ ~s.eRead
    /\ s' = [s EXCEPT !.eRead = s.visible = 2, !.memorySafe = @ /\ s.oldBody]
(* This reclaims only old payloads, not the routing anchors. Anchor retirement
   is Lifetime's normalization obligation. Active snapshot registrations survive
   segment handoffs; checking Active alone is the intentional broken variant. *)
ReclaimOldBody == /\ s.writer = "done" /\ s.status = "committed" /\ s.oldBody
    /\ (\A r \in Readers : ~s.segment[r])
    /\ (~s.eActive \/ Fault = "IgnoreE")
    /\ (Visibility # "mvcc" \/ Fault = "IgnoreSnapshot"
         \/ \A r \in Readers : ~s.tx[r] \/ s.snap[r] # 1)
    /\ s' = [s EXCEPT !.oldBody = FALSE, !.reclaimed = TRUE]
Crash == /\ ~s.crash
    /\ s' = [s EXCEPT !.crash = TRUE, !.recovery = TRUE,
        !.tx = [r \in Readers |-> FALSE], !.segment = [r \in Readers |-> FALSE],
        !.pc = [r \in Readers |-> "done"], !.attempts = 0,
        !.memo = [r \in Readers |-> 0], !.reads = [r \in Readers |-> 0],
        !.links = [o \in Objects |-> IF Fault = "TrustCells" THEN 2 ELSE 1],
        !.status = "pending", !.epoch = 2]
Rebuild == /\ s.recovery
    /\ s' = [s EXCEPT !.recovery = FALSE, !.writer = "done",
        !.status = IF s.durable = "none" THEN "aborted" ELSE s.durable,
        !.visible = IF s.durable = "committed" THEN 2 ELSE 1,
        !.links = [o \in Objects |-> IF s.durable = "committed" THEN 2
                     ELSE IF Fault = "TrustCells" THEN s.links[o] ELSE 1]]
Actions == BeginWrite \/ (\E o \in Objects : Initialize(o) \/ Link(o))
    \/ FlushData \/ PersistDecision \/ TerminalRelease \/ FinishWrite
    \/ (\E r \in Readers : BeginTx(r) \/ BeginRead(r) \/ Forward(r) \/ Decision(r)
        \/ Bounds(r) \/ Refresh(r) \/ Decode(r) \/ Post(r) \/ Canonical(r)
        \/ EndTx(r) \/ Handoff(r) \/ Resume(r))
    \/ Unrelated \/ FinishE \/ TraceRead \/ ReclaimOldBody \/ Crash \/ Rebuild
(* Read-interval audit, never consulted by selection or certification. This
   distinguishes an intrinsically stale result from a read that validly
   overlapped a commit. It resets for EACH read, including a cached read. *)
Next == /\ Actions
    /\ seen' = [r \in Readers |->
        LET after == IF Visibility = "mvcc" THEN s'.snap[r] ELSE s'.visible
        IN IF s.pc[r] = "idle" /\ s'.pc[r] \in {"forward", "decode"}
           THEN {Expected(r), after}
           ELSE IF r \in Active THEN seen[r] \cup {Expected(r), after}
           ELSE seen[r]]
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.status \in {"pending", "committed", "aborted"}
    /\ s.visible \in 1..2 /\ s.links \in [Objects -> 1..2]
    /\ s.selected \in [Readers -> 0..2] /\ s.memo \in [Readers -> 0..2]
    /\ s.reads \in [Readers -> 0..2] /\ s.snap \in [Readers -> 1..2]
    /\ seen \in [Readers -> SUBSET (1..2)]
ReadMemorySafe == s.memorySafe
CommittedBodyOnly == s.publicationSafe
AcceptedValueCorrect == s.resultSafe
FixedSnapshotCorrect == s.snapshotSafe
CommittedRouteCoverage == ~s.recovery /\ (s.status = "committed" \/ s.visible = 2)
                          => \A o \in Objects : s.links[o] = 2
NoDirectWitness == ~(s.atomicObserved /\ s.decisionObserved /\ s.returned > 0)
NoRefreshWitness == ~(s.refreshed /\ s.returned > 0)
NoMemoWitness == ~s.warmMemo
NoRecertWitness == ~s.recert
NoFallbackWitness == ~s.fallback
NoRecoveryWitness == ~s.recoveredRead
NoTraceWitness == ~s.eRead
NoHistoricalWitness == ~s.historicalRead
NoReclaimWitness == ~s.reclaimed
=============================================================================
