------------------------- MODULE CrossStreamFrontier -------------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANTS Scenario, Fault
ASSUME Scenario \in {"live","empty","tail","tailclear","uncommitted","undo",
  "missingcarrier","duplicateordinal","baddigest","wrongnonce","retryhole",
  "missingsealbody","badsealbody","missingobjectbody","missingtailbody","reusedobjectbody"}
ASSUME Fault \in {"none","OmitA","DropCumulativeA","PartialCut","DropGcCut",
  "WrongProof","WrongGlobal","WrongTableClear","WrongSize","DropFloors",
  "IgnoreUndo","EarlySeal","EarlyTrim","RetireRequiredProof","RetireUncoveredTail",
  "ReadableSealFallback","IgnoreEnvelope","MixRetryNonce","IgnoreClosure",
  "AcceptCoveredOrdinary","AcceptCoveredGc","AcceptRawOrphan","OlderBodyFallback",
  "EarlyAdmission","SplitMixedTail","ReuseLiveBody"}

\* Two application streams. Positions 2 and 4 close whole mixed transactions;
\* position 1 is inside a transaction. Scope/record identities are finite tokens.
Streams == {"A", "B"}
Classes == {"proof", "global", "table", "size", "floors"}
OldCuts == [a \in Streams |-> IF a = "A" THEN 2 ELSE 0]
CaptureCuts == [a \in Streams |-> 2]
EmptyCapture == Scenario = "empty"
TailScenario == Scenario \in {"tail", "tailclear", "uncommitted"}
BadBatch == Scenario \in {"missingcarrier", "duplicateordinal", "baddigest", "wrongnonce", "retryhole"}
Direct == BadBatch \/ Scenario \in {"missingsealbody", "badsealbody", "missingobjectbody", "missingtailbody", "reusedobjectbody"}
Root2 == IF EmptyCapture THEN {} ELSE {1}
\* Recorded next-ID, object1 version floor, stream-namespace floor, app count.
\* 33 is durable input authority, not an unrecorded process-local reservation.
OldFloors == <<33, 1, 3, 1>>
NewFloors == <<33, 2, 3, 2>>
\* Flat semantic GCRL2 records, not an ObjectId->address checkpoint/index.
\* Tuple fields: ID, version, canonical original LP, kind, layout, content, body.
Proof1 == <<1, 1, "OA", "struct", 7, "content1", 1>>
Proof2 == <<1, 2, "OB", "struct", 7, "content2", 2>>
Proof17 == <<17, 1, "OD", "struct", 7, "content17", 17>>
OldData == <<<<"proof", Proof1>>, <<"proof", Proof17>>,
  <<"global", <<"G", 1, {1}>>>>, <<"table", <<"T", 1, {17}>>>>,
  <<"size", <<1, 1>>>>, <<"floors", OldFloors>>>>
CorrectData == <<<<"proof", Proof2>>, <<"global", <<"G", 2, Root2>>>>,
  <<"table", <<"T", 2, {}>>>>, <<"size", <<2, 2>>>>, <<"floors", NewFloors>>>>
NewData == [i \in 1..5 |-> CASE
    Fault = "WrongProof" /\ i = 1 -> <<"proof", Proof1>>
  [] Fault = "WrongGlobal" /\ i = 2 -> <<"global", <<"wrong-G", 1, {17}>>>>
  [] Fault = "WrongTableClear" /\ i = 3 -> <<"table", <<"T", 1, {17}>>>>
  [] Fault = "WrongSize" /\ i = 4 -> <<"size", <<1, 1>>>>
  [] Fault = "DropFloors" /\ i = 5 -> <<"floors", OldFloors>>
  [] OTHER -> CorrectData[i]]
Data(n) == IF n \in {10, 20} THEN OldData ELSE NewData
Batch(n) == {[serial |-> IF n = 10 THEN 1 ELSE 2, nonce |-> n,
  ordinal |-> i, class |-> Data(n)[i][1], payload |-> Data(n)[i][2]]
  : i \in DOMAIN Data(n)}
OldBatch == Batch(10)
AbandonedBatch == Batch(20)
NewBatch == Batch(21)
Digest(b) == {<<c.ordinal, c.class, c.payload>> : c \in b}
Counts(b) == [k \in Classes |-> Cardinality({c \in b : c.class = k})]
Ordinals(b) == {c.ordinal : c \in b}
NewCuts == CASE Fault = "OmitA" -> [a \in {"B"} |-> 2]
  [] Fault = "DropCumulativeA" -> [a \in Streams |-> IF a = "A" THEN 0 ELSE 2]
  [] Fault = "PartialCut" -> [a \in Streams |-> IF a = "B" THEN 1 ELSE 2]
  [] OTHER -> CaptureCuts
Cuts(e) == IF e = 1 THEN OldCuts ELSE NewCuts
Cut(e,a) == IF a \in DOMAIN Cuts(e) THEN Cuts(e)[a] ELSE 0
GcCut(e) == IF e = 1 \/ Fault = "DropGcCut" THEN 0 ELSE 1
Seal(e) == [serial |-> e, nonce |-> IF e = 1 THEN 10 ELSE 21,
  scope |-> <<9,7>>, cuts |-> Cuts(e), gcCut |-> GcCut(e),
  total |-> IF e = 1 THEN 6 ELSE 5,
  counts |-> Counts(IF e = 1 THEN OldBatch ELSE NewBatch),
  digest |-> Digest(IF e = 1 THEN OldBatch ELSE NewBatch),
  layout |-> 7, undoResolved |-> Fault # "IgnoreUndo"]
Max(x) == CHOOSE m \in x : \A n \in x : n <= m
VisibleBatch(records,e) == {c \in records : c.serial = e /\ c.nonce = Seal(e).nonce}
BatchClosed(b,e) == /\ Cardinality(b) = Seal(e).total
  /\ Ordinals(b) = 1..Seal(e).total
  /\ \A i \in Ordinals(b) : Cardinality({c \in b : c.ordinal = i}) = 1
  /\ Counts(b) = Seal(e).counts /\ Digest(b) = Seal(e).digest
  /\ \A c \in b : c.serial = e /\ c.nonce = Seal(e).nonce
EnvelopeValid(e) == /\ Seal(e).scope = <<9,7>> /\ Seal(e).layout = 7
  /\ Seal(e).undoResolved /\ DOMAIN Cuts(e) \subseteq Streams
  /\ \A a \in DOMAIN Cuts(e) : Cuts(e)[a] \in {0,2,4}
\* No reader oracle asserts DOMAIN cuts = all streams present at capture.
\* Only the writer knows that inventory and must prove snapshot completeness.

Candidate(id,v,o,src,body) == [id |-> id, version |-> v, origin |-> o, source |-> src, body |-> body]
FromProof(c) == Candidate(c.payload[1], c.payload[2], c.payload[3], "batch", c.payload[7])
Ordinary1 == Candidate(1,1,"OA","A",1)
Ordinary17 == Candidate(17,1,"OD","A",17)
Ordinary2 == Candidate(1,2,"OB","B",2)
OldGc == Candidate(1,1,"OA","oldGC",1)
Tail3 == Candidate(1,3,"OT","tail",3)
Raw9 == Candidate(1,9,"raw","raw",9)

VARIABLE s
vars == <<s>>
InitialRecords == OldBatch \cup (IF Direct THEN AbandonedBatch \cup NewBatch ELSE {})
FixtureRecords == CASE Scenario \in {"missingcarrier", "retryhole"} ->
    {c \in InitialRecords : ~(c.nonce = 21 /\ c.ordinal = 1)}
  [] Scenario = "wrongnonce" -> {IF c.nonce = 21 /\ c.ordinal = 1
      THEN [c EXCEPT !.nonce = 22] ELSE c : c \in InitialRecords}
  [] Scenario = "duplicateordinal" -> InitialRecords \cup
      {[c EXCEPT !.ordinal = 1] : c \in {d \in NewBatch : d.ordinal = 2}}
  [] Scenario = "baddigest" -> {IF c.nonce = 21 /\ c.ordinal = 1
      THEN [c EXCEPT !.payload = Proof1] ELSE c : c \in InitialRecords}
  [] OTHER -> InitialRecords
Init == s = [phase |-> IF Direct THEN "discover" ELSE "run", pc |-> 0,
  records |-> FixtureRecords, seals |-> IF Direct THEN {1,2} ELSE {1},
  envelopes |-> IF Scenario = "missingsealbody" THEN {1} ELSE {1,2},
  origins |-> IF Direct THEN {"A"} ELSE Streams, gcOld |-> TRUE,
  bodies |-> {1,2,3,17,9} \ (IF Scenario = "missingobjectbody" THEN {2}
       ELSE IF Scenario = "missingtailbody" THEN {3} ELSE {}),
  bodyGen |-> [b \in {1,2,3,17,9} |-> IF b = 2 /\ Scenario = "reusedobjectbody" THEN 2 ELSE 1],
  tailCommitted |-> Scenario = "missingtailbody", tailVisible |-> Scenario = "missingtailbody",
  tailStaged |-> Scenario = "missingtailbody", undoResolved |-> Scenario # "undo",
  layoutsPinned |-> TRUE, published |-> FALSE, sealedReady |-> FALSE,
  retired |-> Direct, ack |-> 0, crashed |-> FALSE,
  selected |-> 0, parsed |-> {}, envelopeOK |-> FALSE, closureOK |-> FALSE,
  metadataDone |-> FALSE, candidates |-> {}, chosen |-> 0,
  global |-> {}, tableRoot |-> {}, size |-> 0, floors |-> <<0,0,0,0>>,
  reads |-> {}, resident |-> {}, error |-> FALSE, admitted |-> FALSE, done |-> FALSE]

StageAbandoned == /\ s.phase = "run" /\ s.pc = 0
  /\ s' = [s EXCEPT !.records = @ \cup AbandonedBatch, !.pc = 1,
       !.undoResolved = TRUE]
Build == /\ s.phase = "run" /\ s.pc = 1
  /\ s' = [s EXCEPT !.records = IF Fault = "EarlySeal" THEN @ ELSE @ \cup NewBatch,
       !.undoResolved = Fault # "IgnoreUndo", !.pc = 2]
Publish == /\ s.phase = "run" /\ s.pc = 2
  /\ \E commit \in BOOLEAN, acknowledge \in BOOLEAN :
    s' = [s EXCEPT !.seals = IF commit THEN @ \cup {2} ELSE @,
      !.published = commit, !.sealedReady = BatchClosed(VisibleBatch(s.records,2),2),
      !.ack = IF acknowledge THEN IF commit THEN 2 ELSE 1 ELSE 0, !.pc = 3]
AppendTail == /\ s.phase = "run" /\ s.pc = 3
  /\ s' = [s EXCEPT !.tailStaged = TailScenario,
      !.tailCommitted = TailScenario /\ Scenario # "uncommitted",
      !.tailVisible = TailScenario /\ Scenario # "uncommitted", !.pc = 4]
Retire == /\ s.phase = "run" /\ s.pc = 4
  /\ \E removeA \in BOOLEAN, removeOldControl \in BOOLEAN :
    LET allowed == 2 \in s.seals \/ Fault = "EarlyTrim"
    IN s' = [s EXCEPT !.retired = allowed,
      !.origins = IF allowed THEN IF removeA THEN {} ELSE {"A"} ELSE @,
      !.seals = IF 2 \in s.seals /\ removeOldControl THEN @ \ {1} ELSE @,
      !.records = IF Fault = "RetireRequiredProof" /\ allowed
          THEN {c \in @ : ~(c.nonce = 21 /\ c.ordinal = 1)}
          ELSE IF 2 \in s.seals /\ removeOldControl THEN {c \in @ : c.nonce # 10} ELSE @,
      !.bodyGen[1] = IF allowed /\ removeA THEN 2 ELSE @,
      !.bodyGen[2] = IF allowed /\ Fault = "ReuseLiveBody" THEN 2 ELSE @,
      !.tailVisible = IF Fault = "RetireUncoveredTail" THEN FALSE ELSE @, !.pc = 5]
BeginRecovery == /\ s.phase = "run" /\ s.pc = 5
  /\ s' = [s EXCEPT !.phase = "discover"]
Discover == /\ s.phase = "discover"
  /\ s' = [s EXCEPT !.selected = IF Fault = "ReadableSealFallback" /\ 2 \in s.seals
      THEN 1 ELSE Max(s.seals), !.phase = "envelope"]
ReadEnvelope == /\ s.phase = "envelope"
  /\ LET valid == s.selected \in s.envelopes /\ EnvelopeValid(s.selected) /\ s.layoutsPinned
           /\ ~(s.selected = 2 /\ Scenario = "badsealbody")
         bypass == Fault = "IgnoreEnvelope"
     IN s' = [s EXCEPT !.envelopeOK = valid \/ bypass, !.error = ~valid /\ ~bypass,
       !.phase = IF valid \/ bypass THEN "batch" ELSE "install"]
ReadBatch == /\ s.phase = "batch"
  /\ LET actual == VisibleBatch(s.records,s.selected)
         parsed == IF Fault = "MixRetryNonce" /\ s.selected = 2
           THEN actual \cup {c \in s.records : c.nonce = 20 /\ c.ordinal = 1} ELSE actual
     IN s' = [s EXCEPT !.parsed = parsed, !.phase = "closure"]
ValidateClosure == /\ s.phase = "closure"
  /\ LET valid == BatchClosed(s.parsed,s.selected)
         bypass == Fault = "IgnoreClosure"
     IN s' = [s EXCEPT !.closureOK = valid \/ bypass, !.error = ~valid /\ ~bypass,
       !.phase = IF valid \/ bypass THEN "metadata" ELSE "install"]
Payload(k) == CHOOSE c \in s.parsed : c.class = k
SnapshotProofs == {FromProof(c) : c \in {d \in s.parsed : d.class = "proof"}}
EligibleOrdinary == (IF "A" \in s.origins /\ (Cut(s.selected,"A") < 2 \/ Fault = "AcceptCoveredOrdinary")
    THEN {Ordinary1, Ordinary17} ELSE {})
  \cup (IF "B" \in s.origins /\ Cut(s.selected,"B") < 2 THEN {Ordinary2} ELSE {})
EligibleGc == IF s.gcOld /\ (GcCut(s.selected) < 1 \/ Fault = "AcceptCoveredGc") THEN {OldGc} ELSE {}
TailEligible == s.tailVisible /\ Cut(s.selected,"B") < 4
ScanMetadata == /\ s.phase = "metadata"
  /\ LET bUpdate == "B" \in s.origins /\ Cut(s.selected,"B") < 2
         tail == TailEligible
         roots == IF Fault = "SplitMixedTail" /\ tail THEN Root2
           ELSE IF tail /\ Scenario = "tailclear" THEN {}
           ELSE IF tail THEN {1} ELSE IF bUpdate THEN Root2 ELSE Payload("global").payload[3]
         tab == IF tail \/ bUpdate THEN {} ELSE Payload("table").payload[3]
         size == IF tail THEN 3 ELSE IF bUpdate THEN 2 ELSE Payload("size").payload[2]
     IN s' = [s EXCEPT !.candidates = SnapshotProofs \cup EligibleOrdinary \cup EligibleGc
         \cup (IF tail THEN {Tail3} ELSE {}) \cup (IF Fault = "AcceptRawOrphan" THEN {Raw9} ELSE {}),
       !.global = roots, !.tableRoot = tab, !.size = size,
       !.floors = IF tail THEN <<33,3,3,3>> ELSE IF bUpdate THEN NewFloors ELSE Payload("floors").payload,
       !.metadataDone = TRUE, !.phase = "reduce"]
Versions == {c.version : c \in {d \in s.candidates : d.id = 1}}
Reduce == /\ s.phase = "reduce"
  /\ s' = [s EXCEPT !.chosen = IF Versions = {} THEN 0 ELSE Max(Versions), !.phase = "body"]
Required == s.global \cup s.tableRoot
BodyReadable(v) == IF v \in DOMAIN s.bodyGen THEN v \in s.bodies /\ s.bodyGen[v] = 1 ELSE FALSE
SelectedMissing == 1 \in Required /\ ~BodyReadable(s.chosen)
ReadSelected == /\ s.phase = "body"
  /\ LET fallback == SelectedMissing /\ Fault = "OlderBodyFallback"
     IN s' = [s EXCEPT !.chosen = IF fallback THEN 1 ELSE @,
       !.reads = IF Required = {} THEN {} ELSE IF fallback THEN {1} ELSE {s.chosen},
       !.error = SelectedMissing /\ ~fallback,
       !.resident = IF Required = {} \/ (SelectedMissing /\ ~fallback) THEN {} ELSE Required,
       !.phase = "install"]
Install == /\ s.phase = "install" \/ (Fault = "EarlyAdmission" /\ s.phase = "closure")
  /\ s' = [s EXCEPT !.phase = "done", !.admitted = ~s.error, !.done = TRUE]
Crash == /\ ~s.crashed /\ ~s.done
  /\ s' = [s EXCEPT !.phase = "discover", !.crashed = TRUE, !.selected = 0,
       !.parsed = {}, !.envelopeOK = FALSE, !.closureOK = FALSE, !.metadataDone = FALSE,
       !.candidates = {}, !.chosen = 0, !.global = {}, !.tableRoot = {}, !.size = 0,
       !.floors = <<0,0,0,0>>, !.reads = {}, !.resident = {}, !.error = FALSE,
       !.admitted = FALSE, !.done = FALSE]
Step == StageAbandoned \/ Build \/ Publish \/ AppendTail \/ Retire \/ BeginRecovery
  \/ Discover \/ ReadEnvelope \/ ReadBatch \/ ValidateClosure \/ ScanMetadata
  \/ Reduce \/ ReadSelected \/ Install
Next == Step \/ Crash
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Step)
EventuallyComplete == <>s.done

TypeOK == /\ s.phase \in {"run","discover","envelope","batch","closure","metadata","reduce","body","install","done"}
  /\ s.pc \in 0..5 /\ s.seals \in SUBSET {1,2} /\ s.seals # {}
  /\ s.selected \in 0..2 /\ s.origins \subseteq Streams /\ s.chosen \in {0,1,2,3,9}
  /\ s.global \subseteq {1,17} /\ s.tableRoot \subseteq {1,17}
  /\ s.resident \subseteq {1,17} /\ s.size \in 0..3
  /\ s.bodyGen \in [{1,2,3,17,9} -> {1,2}]
WriterCapturedStreamsComplete == s.published => DOMAIN NewCuts = Streams
WriterCumulativeCuts == s.published => \A a \in Streams : a \in DOMAIN NewCuts /\ NewCuts[a] >= OldCuts[a]
WriterClosedCuts == s.published => \A a \in DOMAIN NewCuts : NewCuts[a] = CaptureCuts[a]
WriterGcCoverage == s.published => GcCut(2) = 1
WriterSnapshotSemantics == s.published => NewData = CorrectData
WriterRecordedFrontiers == s.published => NewData[5][2] = NewFloors
WriterUndoResolved == s.published => s.undoResolved /\ Seal(2).undoResolved
WriterDependenciesBeforeSeal == s.published => s.sealedReady
WriterRetirementAfterCommit == s.retired => 2 \in s.seals
WriterRequiredProofRetained == s.published /\ s.retired => BatchClosed(VisibleBatch(s.records,2),2)
WriterUncoveredTailRetained == s.tailCommitted => s.tailVisible
WriterRequiredBodyGeneration == s.published /\ s.retired => s.bodyGen[2] = 1
NewestCommittedSealSelected == s.selected # 0 => s.selected = Max(s.seals)
RetryNonceIsolated == \A c \in s.parsed : c.serial = s.selected /\ c.nonce = Seal(s.selected).nonce
AdmissionAfterClosure == s.admitted => s.envelopeOK /\ s.closureOK /\ s.metadataDone /\ s.done /\ ~s.error
MetadataAfterValidatedClosure == s.metadataDone =>
  /\ s.selected \in s.envelopes /\ EnvelopeValid(s.selected) /\ s.layoutsPinned
  /\ ~(s.selected = 2 /\ Scenario = "badsealbody")
  /\ BatchClosed(s.parsed,s.selected)
CoveredHistoryIneligible == s.metadataDone =>
  /\ Cut(s.selected,"A") >= 2 => \A c \in s.candidates : c.source # "A"
  /\ GcCut(s.selected) >= 1 => \A c \in s.candidates : c.source # "oldGC"
OnlyCommittedCandidates == s.metadataDone => Raw9 \notin s.candidates
TailExpected == s.tailCommitted
ExpectedRoot == IF TailExpected /\ Scenario = "tailclear" THEN {} ELSE IF TailExpected THEN {1} ELSE Root2
ExpectedVersion == IF TailExpected THEN 3 ELSE 2
ExactRootTableSize == s.metadataDone => s.global = ExpectedRoot /\ s.tableRoot = {} /\ s.size = ExpectedVersion
RecordedFrontiersPreserved == s.metadataDone => s.floors = <<33,ExpectedVersion,3,ExpectedVersion>>
HighestMetadataBeforeBody == s.phase \in {"body","install","done"} /\ s.metadataDone /\ ~s.error => s.chosen = ExpectedVersion
NoStaleResurrection == s.admitted /\ 1 \in s.resident => s.chosen = ExpectedVersion
DeadIdExcluded == s.admitted => 17 \notin s.resident
DeadPayloadNotRead == s.global = {} /\ s.tableRoot = {} => s.reads = {}
BadClosureRejected == Direct /\ (BadBatch \/ Scenario \in {"missingsealbody","badsealbody"}) /\ s.done => s.error /\ ~s.admitted /\ ~s.metadataDone
MissingSelectedBodyRejected == Scenario \in {"missingobjectbody","missingtailbody","reusedobjectbody"} /\ s.done => s.error /\ ~s.admitted
GoodRecoverySucceeds == ~Direct /\ s.done => s.admitted /\ ~s.error /\ s.resident = ExpectedRoot
ErrorNeverAdmits == s.error => ~s.admitted
NoIndependentCaptureWitness == ~(s.done /\ s.admitted /\ s.selected = 2 /\ s.origins = {} /\ s.seals = {2} /\ s.gcOld /\ s.bodyGen[1] = 2)
NoResidualOldBytesWitness == ~(s.done /\ s.admitted /\ s.selected = 2 /\ s.origins = {"A"} /\ s.gcOld /\ s.chosen = 2)
NoRetryIsolationWitness == ~(s.done /\ s.admitted /\ s.selected = 2 /\ AbandonedBatch \subseteq s.records /\ RetryNonceIsolated)
NoLostAckCommitWitness == ~(s.done /\ s.admitted /\ s.selected = 2 /\ s.ack = 0 /\ s.crashed)
NoRejectedAttemptWitness == ~(s.done /\ s.admitted /\ s.selected = 1 /\ NewBatch \subseteq s.records /\ s.ack = 1)
NoMissingCarrierErrorWitness == ~(Scenario = "retryhole" /\ s.done /\ s.error /\ s.selected = 2 /\ 1 \in s.seals /\ AbandonedBatch \subseteq s.records)
NoTailWinnerWitness == ~(Scenario = "tail" /\ s.done /\ s.admitted /\ s.chosen = 3 /\ s.selected = 2)
NoRootClearWitness == ~(Scenario = "tailclear" /\ s.done /\ s.admitted /\ s.resident = {} /\ s.size = 3)
=============================================================================
