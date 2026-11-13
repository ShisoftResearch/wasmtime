------------------------------ MODULE Backoff ------------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, Change, PolicyAcceptsChange
VARIABLE s
vars == <<s>>
Tx == {1, 2}
Empty == [valid |-> FALSE, tx |-> 0, generation |-> 0,
          epoch |-> 0, value |-> 0]
Init == s = [tx |-> 1, backoff |-> [t \in Tx |-> FALSE],
    failed |-> {}, terminal |-> FALSE, terminalSeen |-> FALSE,
    enabled |-> TRUE, generation |-> 0, boundaries |-> 0, switches |-> 0,
    epoch |-> 2, value |-> 1, status |-> "stable", changed |-> FALSE,
    repaired |-> FALSE, permission |-> TRUE, phase |-> "idle",
    cache |-> Empty, candidate |-> Empty, guard |-> FALSE,
    results |-> 0, correct |-> TRUE, eligibleRead |-> TRUE,
    contextRead |-> TRUE, fallbackRead |-> FALSE, fallbackError |-> FALSE,
    warmRead |-> FALSE, newTxRead |-> FALSE, returnedRead |-> FALSE,
    failedAt |-> {}, boundaryRead |-> FALSE]

Eligible == s.enabled /\ ~s.terminal /\ ~s.backoff[s.tx]
StampOK(e) == s.status = "stable" /\ s.permission /\ e # 0 /\ e = s.epoch
ContextOK(c) == c.tx = s.tx /\ c.generation = s.generation /\ s.guard
OracleAllows == s.status = "stable" /\ s.permission /\
                (~s.changed \/ PolicyAcceptsChange)

Start == /\ s.phase = "idle" /\ s.results < 2
    /\ LET use == Eligible \/ (Fault = "IgnoreDisabled" /\ s.backoff[s.tx])
       IN s' = [s EXCEPT !.phase = IF use THEN
                    IF s.cache.valid THEN "warmPre" ELSE "capture"
                    ELSE "fallback",
           !.candidate = IF use /\ s.cache.valid THEN s.cache ELSE Empty,
           !.guard = IF use THEN TRUE ELSE @]

Capture == /\ s.phase = "capture" /\ StampOK(s.epoch)
    /\ s' = [s EXCEPT !.candidate = [valid |-> TRUE, tx |-> s.tx,
          generation |-> s.generation, epoch |-> s.epoch, value |-> 0],
          !.phase = "refresh"]
Refresh == /\ s.phase = "refresh" /\ StampOK(s.candidate.epoch)
    /\ s' = [s EXCEPT !.candidate.value = s.value, !.phase = "pin"]
Pin == /\ s.phase = "pin" /\ StampOK(s.candidate.epoch)
    /\ s' = [s EXCEPT !.phase = "coldPre"]
Pre == /\ s.phase \in {"warmPre", "coldPre"}
    /\ StampOK(s.candidate.epoch)
    /\ s' = [s EXCEPT !.phase = IF s.phase = "warmPre" THEN "warmPost" ELSE "coldPost"]

\* A rejection drops both cached and in-flight facts, and the actual guard.
\* None from the witness factory (pending/odd/zero) follows this same edge.
Reject == /\ s.phase \in {"capture", "refresh", "pin", "coldPre",
                           "warmPre", "coldPost", "warmPost"}
    /\ ~StampOK(IF s.phase = "capture" THEN s.epoch ELSE s.candidate.epoch)
    /\ s' = [s EXCEPT !.backoff[s.tx] = TRUE, !.failed = @ \cup {s.tx},
        !.failedAt = @ \cup {s.phase}, !.cache = Empty, !.guard = FALSE,
        !.candidate = IF Fault = "FallbackStale" THEN @ ELSE Empty,
        !.phase = "fallback",
        !.terminal = IF Fault = "ClearTerminal" THEN FALSE ELSE @,
        !.correct = @ /\ ~(Fault = "ReturnRejected" /\
                                     s.phase \in {"coldPost", "warmPost"})]

Accept == /\ s.phase \in {"warmPost", "coldPost"}
    /\ StampOK(s.candidate.epoch)
    /\ s' = [s EXCEPT !.phase = "idle", !.results = @ + 1,
        !.cache = s.candidate,
        !.correct = @ /\ s.candidate.value = s.value /\ s.permission,
        !.eligibleRead = @ /\ Eligible /\ s.tx \notin s.failed,
        !.contextRead = @ /\ ContextOK(s.candidate),
        !.warmRead = @ \/ s.phase = "warmPost",
        !.newTxRead = @ \/ (s.tx = 2 /\ 1 \in s.failed),
        !.boundaryRead = @ \/ s.boundaries > 0]

\* Atomic abstraction of the UNCHANGED original semantic read contract.
\* The optimization neither supplies its discarded value nor grants permission.
Fallback == /\ s.phase = "fallback"
    /\ s' = [s EXCEPT !.phase = "idle", !.results = @ + 1,
        !.fallbackRead = @ \/ (s.backoff[s.tx] /\ OracleAllows),
        !.fallbackError = @ \/ (s.backoff[s.tx] /\ ~OracleAllows),
        !.returnedRead = @ \/ (s.tx = 1 /\ s.switches = 2 /\ OracleAllows),
        !.correct = @ /\ (~OracleAllows \/ Fault # "FallbackStale" \/
                                       s.candidate.value = s.value)]

AuthorityChange == /\ ~s.changed
    /\ s' = [s EXCEPT !.changed = TRUE,
        !.epoch = IF Change = "zero" THEN 0 ELSE 4,
        !.value = IF Change = "commit" THEN 2 ELSE @,
        !.permission = Change # "revoke",
        !.status = IF Change \in {"pending", "odd", "zero"} THEN Change ELSE "stable"]
Repair == /\ s.changed /\ ~s.repaired /\ s.status \in {"pending", "odd"}
    /\ s' = [s EXCEPT !.status = "stable", !.repaired = TRUE]

\* Host/poll/workspace boundaries happen between synchronous read operations.
\* They clear views; host enable/poll regrant cannot erase transaction backoff.
CrossBoundary == /\ s.phase = "idle" /\ s.boundaries < 1
    /\ s' = [s EXCEPT !.boundaries = @ + 1, !.generation = @ + 1,
        !.cache = IF Fault = "RestoreBoundary" THEN @ ELSE Empty,
        !.candidate = Empty, !.guard = FALSE, !.enabled = TRUE,
        !.terminal = IF Fault = "ClearTerminal" THEN FALSE ELSE @,
        !.backoff[s.tx] = IF Fault = "ResetBoundary" THEN FALSE ELSE @]
Switch == /\ s.phase = "idle" /\ s.switches < 2
    /\ LET target == IF s.tx = 1 THEN 2 ELSE 1
       IN s' = [s EXCEPT !.tx = target, !.switches = @ + 1,
          !.generation = @ + 1,
          !.cache = IF Fault = "RestoreSwitch" THEN @ ELSE Empty,
          !.candidate = Empty, !.guard = FALSE,
          !.backoff[target] = IF Fault = "ResetSwitch" THEN FALSE
                             ELSE IF Fault = "GlobalBackoff" THEN s.backoff[s.tx]
                             ELSE @]
Terminal == /\ ~s.terminalSeen
    /\ s' = [s EXCEPT !.terminalSeen = TRUE, !.terminal = TRUE,
        !.cache = Empty, !.candidate = Empty, !.guard = FALSE,
        !.phase = IF s.phase = "idle" THEN "idle" ELSE "fallback"]

Next == Start \/ Capture \/ Refresh \/ Pin \/ Pre \/ Reject \/ Accept
    \/ Fallback \/ AuthorityChange \/ Repair \/ CrossBoundary \/ Switch \/ Terminal
Spec == Init /\ [][Next]_vars
EarlyBypass == s.phase \in {"capture", "refresh", "pin", "coldPre",
    "warmPre", "coldPost", "warmPost"} => Eligible
CorrectResults == s.correct
DisabledCannotRead == s.eligibleRead
FreshContext == s.contextRead
StickyBackoff == \A t \in s.failed : s.backoff[t]
NoBackoffLeak == \A t \in Tx : s.backoff[t] => t \in s.failed
TerminalPreserved == s.terminalSeen => s.terminal
NoWarmWitness == ~s.warmRead
NoFallbackWitness == ~s.fallbackRead
NoFallbackErrorWitness == ~s.fallbackError
NoNewTxWitness == ~s.newTxRead
NoReturnedTxWitness == ~s.returnedRead
NoBoundaryReadWitness == ~s.boundaryRead
NoCaptureFailureWitness == "capture" \notin s.failedAt
NoRefreshFailureWitness == "refresh" \notin s.failedAt
NoPinFailureWitness == "pin" \notin s.failedAt
NoColdPreFailureWitness == "coldPre" \notin s.failedAt
NoWarmPreFailureWitness == "warmPre" \notin s.failedAt
NoColdPostFailureWitness == "coldPost" \notin s.failedAt
NoWarmPostFailureWitness == "warmPost" \notin s.failedAt
=============================================================================
