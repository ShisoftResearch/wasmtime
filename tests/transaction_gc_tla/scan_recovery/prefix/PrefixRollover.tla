-------------------------- MODULE PrefixRollover --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Scenario, Fault
ASSUME Scenario \in {"normal", "missing", "incomplete", "generation", "corrupt"}
VARIABLE s
vars == <<s>>
Object0 == <<0,"object",10,1>>
Object1 == <<1,"object",17,2>>
Root1 == <<1,"root",17,2>>
Layout1 == <<1,"layout",7,2>>
Undo1 == <<1,"undo",42,2>>
Required == {Object0,Object1,Root1,Layout1,Undo1}
NewFacts == CASE Fault = "DropOldTrim" -> Required \ {Object0}
             [] Fault = "DropRoot" -> Required \ {Root1}
             [] Fault = "DropLayout" -> Required \ {Layout1}
             [] Fault = "DropUndo" -> Required \ {Undo1}
             [] Fault = "StaleRoot" -> (Required \ {Root1}) \cup {<<1,"root",17,1>>}
             [] OTHER -> Required
Facts(e) == IF e = 1 THEN {Object0} ELSE NewFacts
ClassCuts(e) == [c \in {"object","root","layout","undo"} |->
  IF e = 2 /\ Fault = "ObjectCutOnly" /\ c # "object" THEN 1 ELSE e]
Progress(e) == [epoch |-> 7, cursor |-> IF e = 2 /\ Fault = "DropProgress" THEN 1 ELSE e,
  phase |-> "copy", reserved |-> 3]
Closure(e) == [incarnation |-> 9, stream |-> 3, exclusive |-> e-1,
  ordinal |-> 0, closingGeneration |-> IF Fault = "WrongGeneration" /\ e = 2 THEN 2 ELSE 1]
Previous(e) == IF e = 2 /\ Fault = "WrongPredecessor" THEN 0 ELSE e-1
BadNewest == Scenario # "normal"
BodyIntegrity(e) == ~(Scenario = "corrupt" /\ e = 2)
BodyReadable(e) == IF e \in 1..2 THEN
  e \in s.pages /\ s.generations[e] = 1 /\ s.bytes[e] = 2 /\ BodyIntegrity(e)
  ELSE FALSE
Init == s = [mode |-> IF BadNewest THEN "discover" ELSE "run", pc |-> 0,
  bytes |-> [e \in 1..2 |-> IF e = 1 THEN 2 ELSE
    IF ~BadNewest THEN 0 ELSE IF Scenario = "incomplete" THEN 1 ELSE 2],
  seals |-> IF BadNewest THEN {1,2} ELSE {1},
  pages |-> IF BadNewest /\ Scenario # "missing" THEN {1,2} ELSE {1},
  generations |-> [e \in 1..2 |-> IF BadNewest /\ Scenario = "generation" /\ e = 2 THEN 2 ELSE 1],
  committed |-> IF BadNewest THEN 2 ELSE 1, head |-> IF BadNewest THEN 2 ELSE 1,
  pending |-> FALSE, accepted |-> FALSE,
  crashed |-> FALSE, selected |-> 0, error |-> FALSE, admitted |-> FALSE, done |-> FALSE,
  retired |-> FALSE, discovered |-> {}]
WritePiece == /\ s.mode = "run" /\ s.pc = 0 /\ s.bytes[2] < 2
  /\ s' = [s EXCEPT !.bytes[2] = @+1, !.pages = @ \cup {2}]
FinishWrite == /\ s.mode = "run" /\ s.pc = 0
  /\ (s.bytes[2] = 2 \/ Fault = "EarlySeal")
  /\ s' = [s EXCEPT !.pc = 1]
PublishSeal == /\ s.mode = "run" /\ s.pc = 1
  /\ \E accepted \in BOOLEAN :
     s' = [s EXCEPT !.pc = 2, !.pending = TRUE, !.accepted = accepted,
       !.seals = IF accepted /\ Fault # "DropBootstrapSeal" THEN @ \cup {2} ELSE @,
       !.committed = IF accepted THEN 2 ELSE 1]
Resolve == /\ s.mode = "run" /\ s.pc = 2
  /\ s' = [s EXCEPT !.pc = 3, !.pending = FALSE, !.head = s.committed]
RetireOld == /\ s.mode = "run" /\ s.pc = 3
  /\ LET remove == s.head = 2 \/ Fault = "RetireBeforeSeal"
     IN s' = [s EXCEPT !.pc = 4, !.pages = IF remove THEN @ \ {1} ELSE @,
          !.seals = IF remove THEN @ \ {1} ELSE @,
          !.retired = remove]
ReuseOld == /\ s.mode = "run" /\ s.pc = 4
  /\ s' = [s EXCEPT !.pc = 5,
      !.generations[1] = IF s.retired THEN 2 ELSE @,
      !.generations[2] = IF Fault = "ReuseNewBundle" THEN 2 ELSE @]
StartRecovery == /\ s.mode = "run" /\ s.pc = 5
  /\ s' = [s EXCEPT !.mode = "discover"]
Crash == /\ s.mode # "done" /\ ~s.crashed
  /\ s' = [s EXCEPT !.mode = "discover", !.crashed = TRUE,
       !.head = 0, !.pending = FALSE, !.selected = 0,
       !.discovered = {}, !.error = FALSE, !.admitted = FALSE]
Discover == /\ s.mode = "discover"
  /\ LET found == s.seals
         candidates == IF Fault = "NewestReadableFallback"
                       THEN {e \in found : BodyReadable(e)} ELSE found
         selected == IF Fault = "AcceptStaged" /\ s.bytes[2] = 2 THEN 2 ELSE
           IF candidates = {} THEN 0 ELSE
           IF Fault = "ChooseOld" THEN CHOOSE e \in candidates : \A x \in candidates : e <= x
           ELSE CHOOSE e \in candidates : \A x \in candidates : e >= x
     IN s' = [s EXCEPT !.mode = "validate", !.discovered = found, !.selected = selected]
Validate == /\ s.mode = "validate"
  /\ LET e == s.selected
         valid == e # 0 /\ e \in s.discovered
           /\ (BodyReadable(e) \/ Fault = "SkipBodyValidation")
           /\ (IF e = 2 THEN
                 Facts(e) = Required /\ ClassCuts(e) = [c \in {"object","root","layout","undo"} |-> 2]
                 /\ Closure(e) = [incarnation |-> 9,stream |-> 3,exclusive |-> 1,ordinal |-> 0,closingGeneration |-> 1]
                 /\ Previous(e) = 1 /\ Progress(e) = [epoch |-> 7,cursor |-> 2,phase |-> "copy",reserved |-> 3]
                 /\ (Fault # "RequireRetiredPredecessor" \/ 1 \in s.pages)
              ELSE TRUE)
     IN s' = [s EXCEPT !.mode = "done", !.error = ~valid,
          !.admitted = valid, !.done = TRUE]
Next == WritePiece \/ FinishWrite \/ PublishSeal \/ Resolve \/ RetireOld
  \/ ReuseOld \/ StartRecovery \/ Crash \/ Discover \/ Validate
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(WritePiece) /\ WF_vars(FinishWrite)
  /\ WF_vars(PublishSeal) /\ WF_vars(Resolve) /\ WF_vars(RetireOld)
  /\ WF_vars(ReuseOld) /\ WF_vars(StartRecovery) /\ WF_vars(Discover) /\ WF_vars(Validate)
EventuallyDone == <>s.done
TypeOK == /\ s.mode \in {"run","discover","validate","done"} /\ s.pc \in 0..5
  /\ s.bytes \in [1..2 -> 0..2] /\ s.pages \subseteq 1..2 /\ s.seals \subseteq 1..2
  /\ s.generations \in [1..2 -> 1..2] /\ s.head \in 0..2
  /\ s.committed \in 1..2 /\ s.selected \in 0..2 /\ s.discovered \subseteq 1..2
  /\ \A b \in {s.pending,s.accepted,s.crashed,s.error,s.admitted,s.done,s.retired} : b \in BOOLEAN
CurrentBundleDurable == s.committed \in s.pages /\ s.bytes[s.committed] = 2
  /\ s.generations[s.committed] = 1
LatestPhysicallyDiscoverable == s.committed \in s.seals
OldTrimFactsPreserved == s.committed = 2 => Object0 \in Facts(2)
ExactRootDischarge == s.committed = 2 => Root1 \in Facts(2)
ExactLayoutDischarge == s.committed = 2 => Layout1 \in Facts(2)
ExactUndoDischarge == s.committed = 2 => Undo1 \in Facts(2)
ClassCutsExact == s.committed = 2 => ClassCuts(2) = [c \in {"object","root","layout","undo"} |-> 2]
ProgressPreserved == s.committed = 2 => Progress(2) = [epoch |-> 7,cursor |-> 2,phase |-> "copy",reserved |-> 3]
ControlClosureExact == s.committed = 2 => Closure(2) = [incarnation |-> 9,stream |-> 3,exclusive |-> 1,ordinal |-> 0,closingGeneration |-> 1]
PredecessorExact == s.committed = 2 => Previous(2) = 1
RetirementAfterReplacement == s.retired => s.committed = 2 /\ 2 \in s.seals
RecoveryLatest == s.done => s.selected = s.committed
NewestCommittedSealSelected == s.mode \in {"validate","done"} =>
  s.selected \in s.discovered /\ \A e \in s.discovered : s.selected >= e
RecoverySucceeds == ~BadNewest /\ s.done => ~s.error /\ s.admitted
MalformedNewestRejected == BadNewest /\ s.done => s.error /\ ~s.admitted
AdmittedBodyReadable == s.admitted => BodyReadable(s.selected)
ErrorDoesNotAdmit == s.done => (s.error = ~s.admitted)
OldReadableInBadFixture == BadNewest => BodyReadable(1) /\ 1 \in s.seals
NoIndependentBundleWitness == ~(s.done /\ ~s.error /\ s.selected = 2
  /\ s.pages = {2} /\ s.seals = {2} /\ s.generations[1] = 2)
NoLostAckCommittedWitness == ~(s.crashed /\ s.pc = 2 /\ s.accepted /\ s.done /\ s.selected = 2)
NoLostAckAbsentWitness == ~(s.crashed /\ s.pc = 2 /\ ~s.accepted /\ s.done /\ s.selected = 1)
NoBadNewestRejectionWitness == ~(BadNewest /\ s.done /\ s.selected = 2
  /\ s.error /\ ~s.admitted /\ BodyReadable(1) /\ 1 \in s.seals)
=============================================================================
