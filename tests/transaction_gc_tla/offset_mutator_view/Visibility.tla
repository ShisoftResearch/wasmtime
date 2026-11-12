----------------------------- MODULE Visibility -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, MVCC, OwnWrites
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "admit", decision |-> "pending", forward |-> 0,
    appended |-> FALSE, decided |-> FALSE, visibleVersion |-> 1,
    capSelected |-> 0, capVersion |-> 0, capWorkspace |-> 0,
    capSnapshot |-> 0, capDecision |-> "pending", capForward |-> 0,
    snapshot |-> 1, workspace |-> 0, staged |-> FALSE, stagedOnce |-> FALSE,
    sampledDecision |-> "pending", sampledForward |-> 0,
    ccValid |-> TRUE, revoked |-> FALSE, expected |-> 0,
    selected |-> 0, reads |-> <<>>, count |-> 0, sampledCC |-> TRUE,
    actualDecision |-> "pending", actualForward |-> 0, actualCC |-> TRUE,
    usedSlow |-> FALSE, transaction |-> 1, capTransaction |-> 0,
    contextBound |-> FALSE, changedTransaction |-> FALSE]
(* Independent oracle: two immutable version bodies, and one local workspace.
   Version 2 has reserved timestamp 2, strictly above snapshot 1. Aborting
   leaves committed stamp reuse possible; no timestamp-order provenance used. *)
Oracle == IF s.staged THEN 3 ELSE
          IF MVCC THEN IF s.decision = "committed" /\ s.snapshot >= 2 THEN 2 ELSE 1
          ELSE IF s.decision = "committed" THEN 2 ELSE 1
Admit == /\ s.phase = "admit"
    /\ s' = [s EXCEPT !.phase = "sample", !.capSelected = Oracle,
        !.capVersion = s.visibleVersion, !.capWorkspace = s.workspace,
        !.capSnapshot = s.snapshot, !.capDecision = s.decision,
        !.capForward = s.forward, !.capTransaction = s.transaction]
AppendVersion == /\ ~s.appended
    /\ s' = [s EXCEPT !.appended = TRUE, !.forward = 2]
Commit == /\ s.appended /\ ~s.decided
    /\ s' = [s EXCEPT !.decision = "committed", !.decided = TRUE,
        !.visibleVersion = 2]
Abort == /\ s.appended /\ ~s.decided
    /\ s' = [s EXCEPT !.decision = "aborted", !.decided = TRUE]
StageWrite == /\ OwnWrites /\ ~s.stagedOnce
    /\ s' = [s EXCEPT !.workspace = @ + 1, !.staged = TRUE,
        !.stagedOnce = TRUE]
RevokePermission == /\ ~s.revoked
    /\ s' = [s EXCEPT !.ccValid = FALSE, !.revoked = TRUE]
NewTransaction == /\ s.phase = "sample" /\ s.count = 1 /\ ~s.changedTransaction
    /\ s' = [s EXCEPT !.transaction = 2, !.changedTransaction = TRUE,
        !.snapshot = IF MVCC /\ s.decision = "committed" THEN 2 ELSE 1,
        !.staged = FALSE, !.workspace = 0]
(* The sampling transition is the semantic read point. Changes AFTER it do
   not retroactively make the copied immutable body an invalid observation. *)
Sample == /\ s.phase = "sample" /\ s.count < 2
    /\ LET decision == IF Fault = "CachedDecision" THEN s.capDecision ELSE s.decision
           forward == IF Fault = "CachedForward" THEN s.capForward ELSE s.forward
           workspaceOK == s.capWorkspace = s.workspace \/ Fault = "IgnoreWorkspace"
           snapshotOK == s.capSnapshot = s.snapshot \/ Fault = "IgnoreSnapshot"
           transactionOK == s.capTransaction = s.transaction \/ Fault = "IgnoreTransaction"
           versionOK == MVCC \/ s.capVersion = s.visibleVersion \/ Fault = "IgnoreCCVersion"
           fast == workspaceOK /\ snapshotOK /\ versionOK /\ transactionOK
           slow == IF s.staged THEN 3 ELSE IF MVCC THEN
                   IF decision = "committed" /\ s.snapshot >= 2 THEN 2 ELSE 1
                   ELSE
                   IF decision = "committed" THEN 2 ELSE 1
           selected == IF Fault = "CachedDecision" THEN slow ELSE
                       IF fast THEN s.capSelected ELSE slow
       IN s' = [s EXCEPT !.phase = "copy", !.sampledDecision = decision,
           !.sampledForward = forward, !.expected = Oracle, !.selected = selected,
           !.sampledCC = s.ccValid \/ Fault = "IgnorePermission",
           !.actualDecision = s.decision, !.actualForward = s.forward,
           !.actualCC = s.ccValid, !.usedSlow = ~fast \/ Fault = "CachedDecision",
           !.contextBound = ~fast \/ (s.capSnapshot = s.snapshot
               /\ s.capTransaction = s.transaction /\ s.capWorkspace = s.workspace)]
Copy == /\ s.phase = "copy"
    /\ s' = [s EXCEPT !.reads = Append(@,[correct |-> s.selected = s.expected,
        authorized |-> s.sampledCC, copied |-> s.sampledCC,
        sampledDecision |-> s.sampledDecision,
        sampledForward |-> s.sampledForward, own |-> s.expected = 3,
        committed |-> s.expected = 2, transaction |-> s.transaction,
        snapshot |-> s.snapshot]), !.count = @ + 1,
        !.phase = IF s.count = 1 THEN "done" ELSE "sample"]
Next == Admit \/ AppendVersion \/ Commit \/ Abort \/ StageWrite
    \/ RevokePermission \/ Sample \/ Copy \/ NewTransaction
Spec == Init /\ [][Next]_vars
ReadsSelectOracle == \A i \in 1..Len(s.reads) :
    s.reads[i].copied => s.reads[i].correct
(* Permission is independently sampled at read time, not manufactured by the
   physical capability. The mutant is exposed at its use/sampling boundary. *)
PermissionSampleValid == s.phase = "copy" => (s.sampledCC => s.actualCC)
ContextBound == s.phase = "copy" => s.contextBound
FreshSlowSamples == s.phase = "copy" /\ s.usedSlow =>
    s.sampledDecision = s.actualDecision /\ s.sampledForward = s.actualForward
NoOwnWriteReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].copied /\ s.reads[i].own
NoCommittedReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].copied /\ s.reads[i].committed
NoAbortReadWitness == ~(s.decision = "aborted" /\ Len(s.reads) > 0)
NoTwoReadsWitness == Len(s.reads) < 2
NoNewSnapshotReadWitness == ~\E i \in 1..Len(s.reads) :
    s.reads[i].copied /\ s.reads[i].transaction = 2 /\ s.reads[i].snapshot = 2
=============================================================================
