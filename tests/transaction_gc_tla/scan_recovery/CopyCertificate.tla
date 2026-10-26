-------------------------- MODULE CopyCertificate --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, ConflictingHistory
ASSUME /\ ConflictingHistory \in BOOLEAN
       /\ Fault \in {"none","EarlyPublish","LostCanonicalOrigin","WrongPrevious",
          "ChangedContent","ChangedLayout","ReadRetiredOrigin","RequireOldProof",
          "AcceptUncommittedCopy","IgnoreOrdinaryConflict","ReuseLiveSource",
          "RetireWithoutReceipt","LostAckAssumeAbsent"}
Original == [incarnation |-> 1, region |-> 0, stream |-> 1, txid |-> 1,
             lp |-> <<8,1,0,1>>, ordinal |-> 0, initialSource |-> <<0,1>>]
OtherOriginal == [Original EXCEPT !.stream = 2]
Certificate(c) == [original |-> IF Fault = "LostCanonicalOrigin" /\ c = 2
                         THEN [Original EXCEPT !.stream = 3, !.lp = <<20,1,1,1>>] ELSE Original,
  object |-> 1, kind |-> 6, version |-> 2, layout |-> IF Fault = "ChangedLayout" /\ c = 2 THEN 8 ELSE 7,
  length |-> 64, content |-> IF Fault = "ChangedContent" /\ c = 2 THEN 88 ELSE 99,
  expected |-> <<IF c = 1 \/ Fault = "WrongPrevious" THEN 0 ELSE 1,1>>,
  predecessor |-> c-1, destination |-> <<c,1>>]
VARIABLE s
vars == <<s>>
Init == s = [mode |-> "work", next |-> 1, bytes |-> [c \in 1..2 |-> 0],
  proofs |-> {}, head |-> 0, waiting |-> FALSE, rejected |-> FALSE,
  app |-> TRUE, receipts |-> {}, available |-> {0,3}, retired |-> {},
  gen |-> [p \in 0..3 |-> 1], appGen |-> 1, proof1Gen |-> 1,
  crashed |-> FALSE, lostAck |-> "none", phase |-> 0,
  selected |-> 0, scanDone |-> FALSE, admitted |-> FALSE, readOK |-> TRUE]
Working == s.mode = "work" /\ ~s.waiting
Good(p) == p \in s.available /\ s.gen[p] = 1
Latest == IF 2 \in s.proofs THEN 2 ELSE IF 1 \in s.proofs THEN 1 ELSE 0
Write ==
  /\ Working /\ s.next <= 2 /\ s.bytes[s.next] < 2
  /\ s' = [s EXCEPT !.bytes[s.next] = @+1,
       !.available = IF s.bytes[s.next] = 1 THEN @ \cup {s.next} ELSE @]
Publish ==
  /\ Working /\ s.next <= 2
  /\ s.bytes[s.next] = 2 \/ Fault = "EarlyPublish"
  /\ \E committed \in BOOLEAN :
    /\ committed \/ ~s.rejected
    /\ s' = [s EXCEPT !.waiting = TRUE, !.rejected = (@ \/ ~committed),
         !.proofs = IF committed THEN @ \cup {s.next} ELSE @,
         !.head = IF committed THEN s.next ELSE @]
Resolve ==
  /\ s.mode = "work" /\ s.waiting
  /\ s' = [s EXCEPT !.waiting = FALSE,
       !.next = IF s.next \in s.proofs THEN @+1 ELSE @,
       !.proofs = IF Fault = "LostAckAssumeAbsent" THEN @ \ {s.next} ELSE @]
Receipt ==
  /\ Working
  /\ \E k \in {0,1} \ s.receipts :
    /\ (k = 0 /\ s.head >= 1) \/ (k = 1 /\ 2 \in s.proofs)
    /\ s' = [s EXCEPT !.receipts = @ \cup {k}]
RetireOrigin ==
  /\ Working /\ s.app
  /\ (0 \in s.receipts /\ s.head >= 1) \/ Fault = "RetireWithoutReceipt"
  /\ s' = [s EXCEPT !.app = FALSE]
RetirePredecessor ==
  /\ Working /\ 1 \in s.proofs /\ 2 \in s.proofs /\ 1 \in s.receipts
  /\ s' = [s EXCEPT !.proofs = @ \ {1}]
RetireSource ==
  /\ Working
  /\ \E p \in {0,1} \ s.retired :
    /\ s.head > p
    /\ s' = [s EXCEPT !.available = @ \ {p}, !.retired = @ \cup {p}]
ReuseSource ==
  /\ Working
  /\ \E p \in {0,1} :
    /\ s.gen[p] = 1 /\ (p \in s.retired \/ Fault = "ReuseLiveSource")
    /\ s' = [s EXCEPT !.gen[p] = 2, !.available = @ \cup {p}]
ReuseLog ==
  /\ Working
  /\ (IF ~s.app /\ s.appGen = 1 THEN
         s' = [s EXCEPT !.appGen = 2]
       ELSE /\ 1 \notin s.proofs /\ s.head = 2 /\ s.proof1Gen = 1
            /\ s' = [s EXCEPT !.proof1Gen = 2])
Crash ==
  /\ ~s.crashed
  /\ s' = [s EXCEPT !.crashed = TRUE, !.mode = "scan", !.phase = 0,
    !.lostAck = IF ~s.waiting THEN "other" ELSE IF s.next \in s.proofs THEN "committed" ELSE "absent"]
ScanProofs ==
  /\ s.mode = "scan" /\ s.phase = 0
  /\ s' = [s EXCEPT !.phase = 1]
ScanApplications ==
  /\ s.mode = "scan" /\ s.phase = 1
  /\ s' = [s EXCEPT !.phase = 2,
       !.selected = IF Fault = "AcceptUncommittedCopy" THEN 3 ELSE Latest]
Install ==
  /\ s.mode = "scan" /\ s.phase = 2
  /\ LET conflict == ConflictingHistory /\ Fault # "IgnoreOrdinaryConflict"
         oldProofRequired == Fault = "RequireOldProof" /\ 2 \in s.proofs /\ 1 \notin s.proofs
         present == s.selected \in s.proofs \/ (s.selected = 0 /\ s.app) \/ s.selected = 3
         accepted == ~conflict /\ ~oldProofRequired /\ present
         readSource == IF Fault = "ReadRetiredOrigin" THEN 0 ELSE s.selected
     IN s' = [s EXCEPT !.mode = IF accepted THEN "ready" ELSE "error",
          !.scanDone = TRUE, !.admitted = accepted, !.readOK = (~accepted \/ Good(readSource))]
Next == Write \/ Publish \/ Resolve \/ Receipt \/ RetireOrigin \/ RetirePredecessor
  \/ RetireSource \/ ReuseSource \/ ReuseLog \/ Crash \/ ScanProofs \/ ScanApplications \/ Install
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Write) /\ WF_vars(Publish) /\ WF_vars(Resolve)
  /\ WF_vars(Receipt) /\ WF_vars(RetireOrigin) /\ WF_vars(RetirePredecessor)
  /\ WF_vars(RetireSource) /\ WF_vars(ReuseSource) /\ WF_vars(ReuseLog)
  /\ WF_vars(ScanProofs) /\ WF_vars(ScanApplications) /\ WF_vars(Install)
TypeOK == /\ s.mode \in {"work","scan","ready","error"} /\ s.next \in 1..3
  /\ s.bytes \in [1..2 -> 0..2] /\ s.proofs \subseteq {1,2} /\ s.head \in 0..2
  /\ s.waiting \in BOOLEAN /\ s.rejected \in BOOLEAN /\ s.app \in BOOLEAN
  /\ s.receipts \subseteq {0,1} /\ s.available \subseteq 0..3 /\ s.retired \subseteq {0,1}
  /\ s.gen \in [0..3 -> 1..2] /\ s.appGen \in 1..2 /\ s.proof1Gen \in 1..2
  /\ s.crashed \in BOOLEAN /\ s.phase \in 0..2 /\ s.selected \in 0..3
  /\ s.scanDone \in BOOLEAN /\ s.admitted \in BOOLEAN /\ s.readOK \in BOOLEAN
  /\ s.lostAck \in {"none","other","committed","absent"}
PublishedCopyComplete == \A c \in s.proofs : s.bytes[c] = 2
CanonicalOriginalStable == \A c \in s.proofs : Certificate(c).original = Original
PreviousSourceExact == \A c \in s.proofs : Certificate(c).expected = <<c-1,1>>
LogicalContentStable == \A c \in s.proofs : Certificate(c).content = 99
LogicalLayoutStable == \A c \in s.proofs : Certificate(c).layout = 7
RetirementHasReceipt == (~s.app => 0 \in s.receipts) /\ (s.head = 2 /\ 1 \notin s.proofs => 1 \in s.receipts)
CurrentProofKept == s.head = 0 \/ s.head \in s.proofs
CurrentSourceReadable == Good(Latest)
OnlyCommittedAdmission == s.admitted => s.selected \in s.proofs \/ (s.selected = 0 /\ s.app)
OrdinaryConflictRejected == s.admitted => ~ConflictingHistory
RecoveryReadSafe == s.readOK
CleanRecoverySucceeds == s.scanDone /\ ~ConflictingHistory => s.admitted
Complete == s.next = 3 /\ ~s.waiting /\ s.proofs = {2} /\ ~s.app
  /\ s.retired = {0,1} /\ s.gen[0] = 2 /\ s.gen[1] = 2 /\ s.appGen = 2 /\ s.proof1Gen = 2
EventuallyTerminal == <>(Complete \/ s.scanDone)
NoIndependentRecoveryWitness == ~(s.scanDone /\ s.admitted /\ s.selected = 2
  /\ ~s.app /\ s.proofs = {2} /\ s.gen[0] = 2 /\ s.gen[1] = 2 /\ s.appGen = 2 /\ s.proof1Gen = 2)
NoLostAckCommitWitness == ~(s.scanDone /\ s.lostAck = "committed" /\ s.admitted)
NoLostAckAbsentWitness == ~(s.scanDone /\ s.lostAck = "absent" /\ s.admitted)
=============================================================================
