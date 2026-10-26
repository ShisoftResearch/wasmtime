-------------------------- MODULE PrefixBootstrap --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Scenario, Fault
ASSUME Scenario \in {"object", "mixed", "carried", "gap", "nonzero",
                     "interior", "scope", "generation", "uncommitted"}
VARIABLE s
vars == <<s>>
GoodInput == Scenario \in {"object", "mixed", "carried"}
BadAnchor == Scenario \in {"interior", "scope", "generation", "uncommitted"}
Object0 == <<0, "object", 10, 1>>
Object1 == <<1, "object", 17, 1>>
Root1 == <<1, "root", 17, 1>>
Layout1 == <<1, "layout", 7, 1>>
Undo1 == <<1, "undo", 42, 1>>
AllFacts == {Object0, Object1, Root1, Layout1, Undo1}
Required(c) == IF c = 1 THEN {Object0} ELSE AllFacts
Cut == IF Scenario = "carried" \/ Fault = "ObjectOnlyTrim" THEN 2 ELSE 1
Facts == CASE Fault = "ObjectOnlyTrim" -> {Object0, Object1}
           [] Fault = "DropRoot" -> Required(Cut) \ {Root1}
           [] Fault = "DropLayout" -> Required(Cut) \ {Layout1}
           [] Fault = "DropUndo" -> Required(Cut) \ {Undo1}
           [] Fault = "StaleCapture" -> (Required(Cut) \ {Root1}) \cup {<<1,"root",17,0>>}
           [] OTHER -> Required(Cut)
Receipt == [incarnation |-> 9, region |-> IF Scenario = "scope" THEN 8 ELSE 7,
  stream |-> 1, exclusiveSequence |-> Cut,
  ordinal |-> IF Scenario = "interior" THEN 1 ELSE 0,
  closingGeneration |-> 1, capture |-> 1, facts |-> Facts]
ReceiptExact == /\ Receipt.incarnation = 9 /\ Receipt.region = 7
  /\ Receipt.stream = 1 /\ Receipt.exclusiveSequence \in {1,2}
  /\ Receipt.ordinal = 0 /\ Receipt.closingGeneration = 1
  /\ Receipt.capture = 1 /\ Receipt.facts = Required(Cut)
AnchorGeneration == IF Scenario = "generation" THEN 2 ELSE 1
AnchorValid == s.bytes = 2 /\ s.commit /\ AnchorGeneration = 1
SafeReceipt == AnchorValid /\ ReceiptExact
InitialBlocks == CASE Scenario = "gap" -> {0,2}
                    [] Scenario = "nonzero" \/ BadAnchor -> {1,2}
                    [] OTHER -> 0..2
Init == s = [mode |-> IF GoodInput THEN "run" ELSE "discover", pc |-> 0,
  bytes |-> IF BadAnchor THEN 2 ELSE 0,
  commit |-> BadAnchor /\ Scenario # "uncommitted", anchor |-> BadAnchor,
  accepted |-> FALSE, blocks |-> InitialBlocks,
  generations |-> [b \in 0..2 |-> 1], retiredByUs |-> {},
  cut |-> 0, position |-> 0, seen |-> {}, selected |-> FALSE,
  error |-> FALSE, admitted |-> FALSE, done |-> FALSE, crashed |-> FALSE]
WritePiece == /\ s.mode = "run" /\ s.pc = 0 /\ s.bytes < 2
  /\ s' = [s EXCEPT !.bytes = @+1]
FinishWrite == /\ s.mode = "run" /\ s.pc = 0
  /\ (s.bytes = 2 \/ Fault = "EarlyReceipt")
  /\ s' = [s EXCEPT !.pc = 1]
Publish == /\ s.mode = "run" /\ s.pc = 1
  /\ \E accepted \in BOOLEAN : s' = [s EXCEPT !.pc = 2,
       !.commit = accepted, !.accepted = accepted]
InstallAnchor == /\ s.mode = "run" /\ s.pc = 2
  /\ s' = [s EXCEPT !.pc = 3, !.anchor = s.commit \/ Fault = "AnchorStaged"]
Retire == /\ s.mode = "run" /\ s.pc = 3
  /\ LET end == IF Fault = "OvertrimMixed" THEN 2 ELSE Cut
         removed == IF s.anchor \/ Fault = "RetireUncommitted" THEN 0..(end-1) ELSE {}
     IN s' = [s EXCEPT !.pc = 4, !.blocks = @ \ removed,
          !.retiredByUs = removed]
Reuse == /\ s.mode = "run" /\ s.pc = 4
  /\ s' = [s EXCEPT !.pc = 5,
       !.generations = [b \in 0..2 |-> IF b \in s.retiredByUs
         \/ (Fault = "ReuseLiveSuffix" /\ b = 2) THEN 2 ELSE 1]]
StartRecovery == /\ s.mode = "run" /\ s.pc = 5
  /\ s' = [s EXCEPT !.mode = "discover"]
Crash == /\ s.mode # "done" /\ ~s.crashed
  /\ s' = [s EXCEPT !.mode = "discover", !.crashed = TRUE,
       !.cut = 0, !.position = 0, !.seen = {}, !.selected = FALSE,
       !.error = FALSE, !.admitted = FALSE]
Discover == /\ s.mode = "discover"
  /\ LET accept == s.anchor /\ (SafeReceipt \/ Fault = "AcceptBadAnchor")
     IN s' = [s EXCEPT !.mode = "open", !.selected = accept,
          !.cut = IF accept THEN Cut ELSE 0,
          !.position = IF accept THEN Cut ELSE
            IF Fault = "GuessNonzeroStart" /\ s.blocks # {} THEN
              CHOOSE b \in s.blocks : \A x \in s.blocks : b <= x
            ELSE 0,
          !.error = s.anchor /\ ~accept]
Open == /\ s.mode = "open"
  /\ s' = [s EXCEPT !.mode = "scan",
       !.error = @ \/ (Fault = "ReadDeletedClosure" /\ s.selected
                       /\ Cut-1 \notin s.blocks)]
Scan == /\ s.mode = "scan" /\ ~s.error /\ s.position <= 2
  /\ LET readable == s.position \in s.blocks /\ s.generations[s.position] = 1
     IN s' = [s EXCEPT !.position = @+1,
          !.seen = IF readable THEN @ \cup {s.position} ELSE @,
          !.error = ~readable /\ Fault # "SkipGap"]
Finish == /\ s.mode = "scan" /\ (s.error \/ s.position = 3)
  /\ s' = [s EXCEPT !.mode = "done", !.done = TRUE, !.admitted = ~s.error]
Next == WritePiece \/ FinishWrite \/ Publish \/ InstallAnchor \/ Retire \/ Reuse
  \/ StartRecovery \/ Crash \/ Discover \/ Open \/ Scan \/ Finish
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(WritePiece) /\ WF_vars(FinishWrite)
  /\ WF_vars(Publish) /\ WF_vars(InstallAnchor) /\ WF_vars(Retire)
  /\ WF_vars(Reuse) /\ WF_vars(StartRecovery) /\ WF_vars(Discover)
  /\ WF_vars(Open) /\ WF_vars(Scan) /\ WF_vars(Finish)
EventuallyDone == <>s.done
TypeOK == /\ s.mode \in {"run","discover","open","scan","done"}
  /\ s.pc \in 0..5 /\ s.bytes \in 0..2 /\ s.blocks \subseteq 0..2
  /\ s.generations \in [0..2 -> 1..2] /\ s.retiredByUs \subseteq 0..2
  /\ s.cut \in 0..2 /\ s.position \in 0..3 /\ s.seen \subseteq 0..2
  /\ \A b \in {s.commit,s.anchor,s.accepted,s.selected,s.error,s.admitted,s.done,s.crashed} : b \in BOOLEAN
PublishedBytesComplete == GoodInput /\ s.commit => s.bytes = 2
PublishedClassesExact == GoodInput /\ s.commit => ReceiptExact
AnchorCommitted == GoodInput /\ s.anchor => s.commit
RetirementAuthorized == s.retiredByUs # {} => s.anchor /\ SafeReceipt
RetiredOnlyCovered == s.retiredByUs \subseteq 0..(Cut-1)
LiveSuffixGeneration == \A b \in s.blocks : s.generations[b] = 1
SelectedReceiptValid == s.selected => SafeReceipt
ReplayStartAuthorized == s.mode \in {"scan","done"} /\ ~s.error =>
  (s.selected \/ s.cut = 0) /\ (s.position = s.cut + Cardinality(s.seen))
AdmissionExact == s.admitted => GoodInput /\ ~s.error
  /\ s.seen = s.cut..2 /\ (s.cut = 0 \/ s.selected)
GoodRecoverySucceeds == GoodInput /\ s.done => s.admitted
MalformedRejected == ~GoodInput /\ s.done => s.error /\ ~s.admitted
NoTransferredClosureWitness == ~(s.done /\ s.admitted /\ s.selected
  /\ Cut-1 \notin s.blocks /\ s.generations[Cut-1] = 2)
NoMixedCarriersWitness == ~(Scenario = "carried" /\ s.done /\ s.admitted
  /\ s.retiredByUs = {0,1} /\ s.seen = {2})
NoLostAckWitness == ~(s.crashed /\ s.pc = 2 /\ s.commit /\ ~s.anchor)
=============================================================================
