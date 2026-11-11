--------------------------- MODULE FreshCaptureScan ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
Max(xs) == CHOOSE x \in xs : \A y \in xs : x >= y
Nil == <<0,0,0,0>>
VARIABLE s
vars == <<s>>
Stamp == <<s.store, s.authority, s.frontier, s.permit>>
Fresh == s.existing = "None" /\ s.selected = 0 /\ ~s.replay
Allowed == /\ (s.existing = "None" \/ Fault = "IgnoreExisting")
           /\ (s.selected = 0 \/ Fault = "IgnoreSelected")
           /\ (~s.replay \/ Fault = "IgnoreReplay")

Init == \E selected \in {0,1}, replay \in BOOLEAN,
           existing \in {"None","Paged","Capture"},
           buildOK \in BOOLEAN, resetOK \in BOOLEAN, floorOK \in BOOLEAN,
           observed \in {0,2} :
  s = [phase |-> "Inspect", selected |-> selected, replay |-> replay,
    existing |-> existing, buildOK |-> buildOK, resetOK |-> resetOK,
    floorOK |-> floorOK, observed |-> observed, previous |-> selected,
    store |-> 1, authority |-> 0, frontier |-> 0, permit |-> 1,
    held |-> TRUE, pending |-> TRUE, stage |-> "None", snap |-> Nil,
    originFresh |-> FALSE, owns |-> FALSE, validated |-> FALSE,
    reset |-> FALSE, epoch |-> 0, epochFloor |-> 1, floorRead |-> FALSE,
    floorAtChoice |-> 0, observedAtChoice |-> 0,
    writes |-> 0, scans |-> 0, transitioned |-> FALSE, retried |-> FALSE,
    usedReuse |-> FALSE, usedFallback |-> FALSE, usedStamp |-> Nil,
    useCut |-> Nil, useFrontier |-> Nil, useView |-> Nil,
    useFresh |-> FALSE, useOwned |-> FALSE, useValid |-> FALSE,
    useHeld |-> FALSE, useReset |-> FALSE, failure |-> "None",
    errorBeforeStart |-> FALSE, replayed |-> FALSE, lostAck |-> FALSE]

Existing == /\ s.phase = "Inspect" /\ s.existing # "None"
  /\ Fault # "IgnoreExisting"
  /\ s' = [s EXCEPT !.phase = "Legacy"]
(* This callback is after stabilize_gc_log_history. Cut validation failure is
   data in Option<Result<OwnedCut>>, not a callback error. Existing mandatory
   first-scan errors remain immediate and are represented separately. *)
FirstScan == /\ s.phase = "Inspect"
  /\ (s.existing = "None" \/ Fault = "IgnoreExisting")
  /\ LET make == Allowed IN
     s' = [s EXCEPT !.phase = IF make /\ ~s.buildOK /\ Fault = "EarlyError"
                              THEN "Failed" ELSE "Decide",
       !.stage = IF ~make THEN "None"
                 ELSE IF s.buildOK \/ Fault = "SkipValidation" THEN "Ok" ELSE "Err",
       !.snap = Stamp, !.originFresh = Fresh,
       !.owns = Fault # "Borrowed", !.validated = s.buildOK, !.scans = @ + 1,
       !.failure = IF make /\ ~s.buildOK /\ Fault = "EarlyError"
                   THEN "Validation" ELSE "None",
       !.errorBeforeStart = make /\ ~s.buildOK /\ Fault = "EarlyError"]
OuterScanFailure == /\ s.phase = "Inspect" /\ s.existing = "None"
  /\ s' = [s EXCEPT !.phase = "Failed", !.failure = "FirstScan", !.stage = "None"]
Decide == /\ s.phase = "Decide"
  /\ s' = [s EXCEPT !.phase =
       IF s.stage # "None" \/ Fresh THEN "Reset"
       ELSE IF s.selected = 0 /\ s.replay THEN "Failed" ELSE "Legacy",
       !.failure = IF s.stage = "None" /\ s.selected = 0 /\ s.replay
                   THEN "MissingReplayProof" ELSE "None"]
(* Coordinator recovery/authority changes are allowed only by leaving the
   reuse path. They may happen under the same permit, so permit identity alone
   is not enough. Production can enforce this structurally, with no new stamp. *)
Transition == /\ s.phase = "Decide" /\ s.stage # "None" /\ ~s.transitioned
  /\ s' = [s EXCEPT !.phase = "Legacy", !.authority = @ + 1,
       !.frontier = @ + 1, !.transitioned = TRUE,
       !.stage = IF Fault = "KeepAcrossTransition" THEN @ ELSE "None"]
Legacy == /\ s.phase = "Legacy"
  /\ s' = [s EXCEPT !.phase = "Reset", !.selected = 0, !.replay = FALSE,
       !.existing = "None", !.authority = @ + 1, !.frontier = @ + 1,
       !.replayed = @ \/ s.replay,
       !.stage = IF Fault = "KeepAcrossTransition" THEN @ ELSE "None"]
(* RAM-only reset under the SAME still-held permit. A reset failure takes
   precedence over a staged validation error, matching the existing order. *)
Reset == /\ s.phase = "Reset"
  /\ s' = [s EXCEPT !.phase = IF s.resetOK THEN "Start" ELSE "Failed",
       !.pending = IF s.resetOK THEN FALSE ELSE @, !.reset = s.resetOK,
       !.failure = IF s.resetOK THEN "None" ELSE "Reset",
       !.frontier = IF Fault = "ResetChangesAuthority" /\ s.resetOK THEN @ + 1 ELSE @]
ReleasePermit == /\ Fault = "ReleasePermit" /\ s.phase = "Start" /\ s.held
  /\ s' = [s EXCEPT !.held = FALSE, !.permit = @ + 1, !.frontier = @ + 1]
ConsumeError == /\ s.phase = "Start" /\ s.stage = "Err" /\ Fault # "DropError"
  /\ s' = [s EXCEPT !.phase = "Failed", !.failure = "Validation",
       !.errorBeforeStart = TRUE, !.stage = "None"]
UsePrepared == /\ s.phase = "Start"
  /\ (s.stage = "Ok" \/ (s.stage = "Err" /\ Fault = "DropError"))
  /\ s' = [s EXCEPT !.phase = "Floor", !.stage = "None", !.usedReuse = TRUE,
       !.usedStamp = Stamp, !.useCut = s.snap, !.useFrontier = s.snap,
       !.useView = IF Fault = "MixedView" THEN Nil ELSE s.snap,
       !.useFresh = s.originFresh, !.useOwned = s.owns, !.useValid = s.validated,
       !.useHeld = s.held, !.useReset = s.reset]
FallbackScan == /\ s.phase = "Start" /\ s.stage = "None"
  /\ s' = [s EXCEPT !.phase = IF s.buildOK THEN "Floor" ELSE "Failed",
       !.scans = @ + 1, !.usedFallback = TRUE,
       !.usedStamp = Stamp, !.useCut = Stamp, !.useFrontier = Stamp, !.useView = Stamp,
       !.useFresh = TRUE, !.useOwned = TRUE, !.useValid = s.buildOK,
       !.useHeld = s.held, !.useReset = s.reset,
       !.failure = IF s.buildOK THEN "None" ELSE "Validation",
       !.errorBeforeStart = ~s.buildOK]
(* Keep the separate physical PGC LP scan, including unselected provisional
   records. Epoch is burned before any later capture preparation can fail. *)
ReadFloor == /\ s.phase = "Floor"
  /\ LET observed == IF Fault = "SkipObservedFloor" THEN 0 ELSE s.observed
         epoch == Max({Max({s.previous,observed}) + 1,s.epochFloor}) IN
     s' = [s EXCEPT !.phase = IF s.floorOK THEN "Prepare" ELSE "Failed",
       !.epoch = IF s.floorOK THEN epoch ELSE 0, !.floorRead = s.floorOK,
       !.floorAtChoice = s.epochFloor, !.observedAtChoice = s.observed,
       !.epochFloor = IF s.floorOK /\ Fault # "ForgetBurn" THEN epoch + 1 ELSE @,
       !.pending = IF s.floorOK THEN TRUE ELSE @,
       !.failure = IF s.floorOK THEN "None" ELSE "Floor"]
WriteProvisional == /\ s.phase = "Prepare"
  /\ s' = [s EXCEPT !.phase = "Provisional", !.writes = @ + 1,
       !.observed = Max({@,s.epoch})]
FailPrepare == /\ s.phase \in {"Prepare","Provisional"}
  /\ s' = [s EXCEPT !.phase = "Failed", !.failure = "Preparation",
       !.pending = FALSE, !.stage = "None"]
Publish == /\ s.phase = "Provisional"
  /\ s' = [s EXCEPT !.phase = "Done", !.selected = s.epoch, !.writes = @ + 1]
LostPublishAck == /\ s.phase = "Provisional"
  /\ s' = [s EXCEPT !.phase = "Failed", !.selected = s.epoch,
       !.writes = @ + 1, !.failure = "Publication", !.lostAck = TRUE]
Retry == /\ s.phase = "Failed" /\ ~s.retried
  /\ s' = [s EXCEPT !.phase = IF Fault = "ReuseAfterFailure" /\ s.usedReuse
                              THEN "Start" ELSE "Inspect",
       !.stage = IF Fault = "ReuseAfterFailure" /\ s.usedReuse THEN "Ok" ELSE "None",
       !.retried = TRUE, !.held = TRUE, !.permit = @ + 1,
       !.frontier = @ + 1, !.authority = @ + 1,
       !.previous = Max({s.previous,s.selected}), !.epoch = 0,
       !.writes = 0, !.scans = 0, !.reset = FALSE, !.floorRead = FALSE,
       !.usedReuse = FALSE, !.usedFallback = FALSE, !.errorBeforeStart = FALSE,
       !.failure = "None"]

Next == Existing \/ FirstScan \/ OuterScanFailure \/ Decide \/ Transition
  \/ Legacy \/ Reset \/ ReleasePermit \/ ConsumeError \/ UsePrepared \/ FallbackScan
  \/ ReadFloor \/ WriteProvisional \/ FailPrepare \/ Publish \/ LostPublishAck \/ Retry
Spec == Init /\ [][Next]_vars

ReuseEligible == s.usedReuse => s.useFresh
ExactAtUse == s.usedReuse =>
  s.useCut = s.usedStamp /\ s.useFrontier = s.usedStamp /\ s.useView = s.usedStamp
OwnedAtUse == s.usedReuse => s.useOwned
ValidatedAtUse == s.usedReuse => s.useValid
SameExclusivePermit == s.usedReuse => s.useHeld
ResetBeforeUse == s.usedReuse => s.useReset
FailureParity == s.errorBeforeStart => ~s.pending /\ s.reset
StagedErrorNoWrites == s.errorBeforeStart => s.writes = 0 /\ s.epoch = 0
NoPrematureWrite == s.writes > 0 =>
  s.floorRead /\ s.useValid /\ s.useOwned /\ s.useHeld
EpochFresh == s.epoch # 0 =>
  s.epoch > s.observedAtChoice /\ s.epoch >= s.floorAtChoice
EpochBurned == s.epoch # 0 => s.epochFloor > s.epoch
UncertainPublicationFenced == s.failure = "Publication" => s.pending
OneScanReuse == s.usedReuse => s.scans = 1
NoReuseSuccess == ~(s.phase = "Done" /\ s.usedReuse)
NoStagedFailure == ~(s.failure = "Validation" /\ s.errorBeforeStart /\ s.reset)
NoResetPrecedence == ~(s.failure = "Reset" /\ s.stage = "Err")
NoTransitionFallback == ~(s.phase = "Done" /\ s.usedFallback /\ s.transitioned)
NoReplayFallback == ~(s.phase = "Done" /\ s.usedFallback /\ s.replayed)
NoRetrySuccess == ~(s.phase = "Done" /\ s.retried)
NoLostAckFallback == ~(s.phase = "Done" /\ s.usedFallback /\ s.lostAck)
NoProvisionalFloor == ~(s.phase = "Done" /\ s.usedReuse /\ s.observedAtChoice = 2
                         /\ s.epoch = 3)
=============================================================================
