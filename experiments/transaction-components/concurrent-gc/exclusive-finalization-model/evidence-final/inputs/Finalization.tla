----------------------------- MODULE Finalization -----------------------------
EXTENDS Integers, FiniteSets, TLC
CONSTANTS Mutation, Scenarios, AckModes, ReceiptModes, HealthModes
VARIABLES scenario, ack, receipt, health, stabilized, started,
          oldPC, newPC, oldOK, newOK, oldHead, newHead,
          oldReads, newReads, fullChecked, slot, pending,
          installed, retired, crashed
vars == <<scenario, ack, receipt, health, stabilized, started,
          oldPC, newPC, oldOK, newOK, oldHead, newHead,
          oldReads, newReads, fullChecked, slot, pending,
          installed, retired, crashed>>

PositionFields == {"block", "generation", "sequence", "entry", "stream"}
LPFields == {"logical_id", "version", "tx_meta", "role", "data_block",
             "data_offset", "data_generation", "crc"}
ExpectedPosition == [x \in PositionFields |-> 0]
ExpectedLP == [x \in LPFields |-> 0]
ExpectedEnvelope == [id |-> 2, closure |-> 0]
\* Values denote equality classes, not serialized bytes. Each LP field can
\* differ independently while remaining a well-formed, semantically valid LP.
ReservedSeal ==
  [serial |-> 2,
   position |-> [x \in PositionFields |-> IF scenario = x THEN 1 ELSE 0],
   lp |-> [x \in LPFields |-> IF scenario = x THEN 1 ELSE 0],
   envelope |-> [id |-> 2, closure |-> IF scenario = "envelope" THEN 1 ELSE 0],
   body |-> scenario # "body", committed |-> scenario # "missing"]
OlderSeal == [ReservedSeal EXCEPT !.serial = 1, !.envelope.id = 1,
                                 !.committed = TRUE, !.body = TRUE]
NewerSeal == [ReservedSeal EXCEPT !.serial = 3, !.envelope.id = 3,
            !.committed = scenario # "provisional-newer",
            !.body = scenario # "corrupt-newer"]
Seals == {OlderSeal, ReservedSeal} \cup
  IF scenario \in {"newer", "corrupt-newer", "provisional-newer"}
  THEN {NewerSeal} ELSE {}
Committed == {s \in Seals : s.committed}
Selected == CHOOSE s \in Committed : \A t \in Committed : s.serial >= t.serial
\* Duplicate committed serials / malformed attempts poison the whole scan;
\* a newer provisional attempt does not become a head.
AttemptOK == scenario \notin {"duplicate-serial", "bad-control-lp", "bad-carrier-lp",
                             "nonsingleton", "duplicate-sequence"}
FullOK == health \notin {"publisher-data", "remote-data", "span", "reserved-bits",
                         "application-log", "removed-stream", "scope"}
SemanticOK == health \notin {"carrier-closure", "floors", "replay", "roots",
                             "copy-proof", "moving-proof"}
GuardOK == scenario # "barrier"
ExtentOK == scenario # "extent"
Durable == ack = "ack" \/ stabilized
Gate == GuardOK /\ ExtentOK /\ Durable
CandidateGate == (GuardOK \/ Mutation = "no-barrier") /\ ExtentOK /\
                 (Durable \/ Mutation = "unstable-ack")
ExactPosition(s) == s.position = ExpectedPosition
ExactLP(s) == s.lp = ExpectedLP
ExactEnvelope(s) == s.envelope = ExpectedEnvelope
Exact(s) == ExactPosition(s) /\ ExactLP(s) /\ ExactEnvelope(s)
CandidateExact(s) ==
  /\ (ExactPosition(s) \/ Mutation = "omit-position")
  /\ (ExactLP(s) \/ Mutation = "omit-lp")
  /\ (ExactEnvelope(s) \/ (Mutation = "envelope-id" /\ s.envelope.id = 2))
\* Receipt validation is not implied by semantic seal validation. Current
\* includes terminal next_block, last-entry count, incarnation, and preimage.
ReceiptPresent == receipt # "absent"
ReceiptCurrent == receipt \notin {"next-link", "tail-count", "incarnation", "changed-lp"}
ReceiptMatch == receipt # "other-record"
ReceiptOK == ack # "ack" \/ (ReceiptPresent /\ ReceiptCurrent /\ ReceiptMatch)
CandidateReceiptOK == ack # "ack" \/
  ((ReceiptPresent \/ Mutation = "missing-receipt") /\
   (ReceiptCurrent \/ Mutation = "receipt-current") /\
   (ReceiptMatch \/ Mutation = "receipt-match"))

Init ==
  /\ scenario \in Scenarios /\ ack \in AckModes
  /\ receipt \in ReceiptModes /\ health \in HealthModes
  /\ stabilized = FALSE /\ started = FALSE
  /\ oldPC = "gate" /\ newPC = "gate" /\ oldOK = FALSE /\ newOK = FALSE
  /\ oldHead = OlderSeal /\ newHead = OlderSeal
  /\ oldReads = 0 /\ newReads = 0 /\ fullChecked = FALSE
  /\ slot = TRUE /\ pending = TRUE /\ installed = FALSE /\ retired = FALSE
  /\ crashed = FALSE
Stabilize ==
  /\ ~started /\ ack = "lost" /\ ~stabilized
  \* Exact extent/header/body/tail preimage and successful final count fence.
  /\ Exact(ReservedSeal) /\ ReservedSeal.committed /\ ReservedSeal.body
  /\ GuardOK /\ ExtentOK /\ receipt \notin {"next-link", "tail-count", "changed-lp"}
  /\ stabilized' = TRUE
  /\ UNCHANGED <<scenario, ack, receipt, health, started,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, pending, installed, retired, crashed>>
Begin ==
  /\ ~started /\ started' = TRUE
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, pending, installed, retired, crashed>>
\* Legacy: preliminary full inventory and attempt/seal scan, exact reservation
\* and receipt, then an independent read_selected (bootstrap + full semantic).
Legacy ==
  /\ started /\ oldPC # "done"
  /\ CASE oldPC = "gate" ->
       /\ oldPC' = IF Gate THEN "full" ELSE "done"
       /\ UNCHANGED <<oldOK, oldHead, oldReads>>
     [] oldPC = "full" ->
       /\ oldPC' = IF FullOK THEN "head" ELSE "done"
       /\ oldReads' = oldReads + 1 /\ UNCHANGED <<oldOK, oldHead>>
     [] oldPC = "head" ->
       /\ oldPC' = IF AttemptOK THEN "exact" ELSE "done"
       /\ oldHead' = Selected /\ oldReads' = oldReads + 1 /\ UNCHANGED oldOK
     [] oldPC = "exact" ->
       /\ oldPC' = IF oldHead.body /\ Exact(oldHead) /\ ReceiptOK
                   THEN "bootstrap" ELSE "done"
       /\ UNCHANGED <<oldOK, oldHead, oldReads>>
     [] oldPC = "bootstrap" ->
       /\ oldPC' = IF AttemptOK /\ Selected.body THEN "semantic" ELSE "done"
       /\ oldReads' = oldReads + 1 /\ UNCHANGED <<oldOK, oldHead>>
     [] oldPC = "semantic" ->
       /\ oldPC' = "done"
       /\ oldOK' = (FullOK /\ SemanticOK /\ ExactEnvelope(Selected))
       /\ oldReads' = oldReads + 1 /\ UNCHANGED oldHead
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       newPC, newOK, newHead, newReads, fullChecked, slot, pending,
       installed, retired, crashed>>
\* Candidate: exactly one unchanged read_selected, followed by narrow checks
\* against its retained selected_seal and the real acknowledged receipt.
Candidate ==
  /\ oldPC = "done" /\ newPC # "done"
  /\ CASE newPC = "gate" ->
       /\ newPC' = IF CandidateGate THEN "bootstrap" ELSE "done"
       /\ UNCHANGED <<newHead, newReads, fullChecked>>
     [] newPC = "bootstrap" ->
       /\ newPC' = IF AttemptOK THEN "body" ELSE "done"
       /\ newHead' = IF Mutation = "fallback" /\ ~Selected.body
                      THEN ReservedSeal ELSE Selected
       /\ newReads' = newReads + 1 /\ UNCHANGED fullChecked
     [] newPC = "body" ->
       /\ newPC' = IF newHead.body THEN "semantic" ELSE "done"
       /\ UNCHANGED <<newHead, newReads, fullChecked>>
     [] newPC = "semantic" ->
       /\ newPC' = IF (FullOK \/ Mutation = "skip-full") /\ SemanticOK
                   THEN "exact" ELSE "done"
       /\ fullChecked' = (Mutation # "skip-full")
       /\ newReads' = newReads + 1 /\ UNCHANGED newHead
     [] newPC = "exact" ->
       /\ newPC' = IF CandidateExact(newHead) THEN "receipt" ELSE "done"
       /\ UNCHANGED <<newHead, newReads, fullChecked>>
     [] newPC = "receipt" ->
       /\ newPC' = "done"
       /\ UNCHANGED <<newHead, newReads, fullChecked>>
  /\ newOK' = (newPC = "receipt" /\ CandidateReceiptOK)
  /\ slot' = IF newOK' \/ (newPC' = "done" /\ Mutation = "drop-error-slot")
             THEN FALSE ELSE slot
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       oldPC, oldOK, oldHead, oldReads, pending, installed, retired, crashed>>
Install ==
  /\ newPC = "done" /\ newOK /\ ~installed /\ ~crashed
  /\ installed' = TRUE /\ pending' = FALSE
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, retired, crashed>>
Retire ==
  /\ (installed \/ (Mutation = "early-retire" /\ newOK)) /\ ~retired /\ ~crashed
  /\ retired' = TRUE
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, pending, installed, crashed>>
ReleaseEarly ==
  /\ Mutation = "early-release" /\ newOK /\ pending
  /\ pending' = FALSE
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, installed, retired, crashed>>
Crash ==
  /\ newPC = "done" /\ ~crashed /\ crashed' = TRUE
  \* The run ends. No online installation/retirement follows a crash.
  \* Recovery is outside this optimization; we assert durable acceptance below.
  /\ UNCHANGED <<scenario, ack, receipt, health, stabilized, started,
       oldPC, newPC, oldOK, newOK, oldHead, newHead, oldReads, newReads,
       fullChecked, slot, pending, installed, retired>>
Next == Stabilize \/ Begin \/ Legacy \/ Candidate \/ Install \/ Retire \/
        ReleaseEarly \/ Crash \/ (newPC = "done" /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

Equivalence == newPC = "done" => oldOK = newOK
AcceptanceSafety == newOK =>
  (Gate /\ Exact(newHead) /\ newHead = Selected /\ newHead.body /\
   AttemptOK /\ FullOK /\ SemanticOK /\ fullChecked /\ ReceiptOK)
Retention == (newPC = "done" /\ ~newOK) => slot /\ pending
RetirementOrder == retired => installed /\ newOK /\ ~pending
PendingOrder == ~pending => installed /\ newOK
ReadSaving == newOK => oldReads = 4 /\ newReads = 2
WitnessAck == ~(newOK /\ ack = "ack" /\ newReads = 2 /\ oldReads = 4)
WitnessLost == ~(newOK /\ ack = "lost" /\ stabilized /\ receipt = "absent")
WitnessUnstable == ~(newPC = "done" /\ ack = "lost" /\ ~stabilized /\ ~newOK /\ slot)
WitnessCorruptHead == ~(newPC = "done" /\ scenario = "corrupt-newer" /\
                       newHead.serial = 3 /\ ~newOK /\ slot)
WitnessProvisional == ~(newOK /\ scenario = "provisional-newer" /\ newHead.serial = 2)
WitnessInventoryReject == ~(newPC = "done" /\ health = "remote-data" /\
                           fullChecked /\ ~newOK /\ slot)
WitnessRetire == ~retired
WitnessCrash == ~(crashed /\ newOK /\ ~installed /\ pending /\ Durable)
=============================================================================
