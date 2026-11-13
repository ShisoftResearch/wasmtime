----------------------------- MODULE PostOnly -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, Change, InitialWitness, MaxEpoch, Policy, DecodeKind
VARIABLES s, possible
vars == <<s, possible>>
Stable(e) == e # 0 /\ e % 2 = 0
Future(e) == IF e = 0 \/ e + 2 > MaxEpoch THEN
                IF Fault = "WrapEpoch" THEN 2 ELSE 0
             ELSE e + 2
Odd(e) == IF Future(e) = 0 THEN 0 ELSE Future(e) - 1
Events == IF Change = "mixed" THEN {"commit", "revoke", "unrelated", "abort"}
          ELSE {Change}
Init == s = [phase |-> "ready", lock |-> "none", writer |-> "idle",
    event |-> "none", changes |-> 0, epoch |-> 2, future |-> 0,
    version |-> 1, visible |-> 11, capVersion |-> 1, body |-> 11,
    witness |-> InitialWitness, pending |-> FALSE, revoked |-> FALSE,
    aborted |-> FALSE, poison |-> FALSE, admission |-> TRUE, closed |-> FALSE,
    count |-> 0, decoded |-> 0, captured |-> FALSE, outcome |-> "none",
    nominated |-> FALSE, lpValueOK |-> FALSE, lpAuthorityOK |-> FALSE,
    lpChanges |-> 0, returned |-> 0, sound |-> TRUE, authorized |-> TRUE, linearizable |-> TRUE,
    reportedDecodeError |-> FALSE, returnedRecert |-> FALSE, returnedFast |-> FALSE, returnedAfterChange |-> FALSE,
    recertTwice |-> FALSE, recerts |-> 0, revokedRejected |-> FALSE,
    pendingRejected |-> FALSE, versionRejected |-> FALSE, gateRejected |-> FALSE,
    errors |-> FALSE, fallbacks |-> FALSE, zeroSeen |-> FALSE]
    /\ possible = FALSE
(* Audit predicates are independent observations at the nominated LP. They are
   NEVER used to enable decode, post acceptance, or canonical recertification.
   Exact semantic version and immutable body provenance are distinct facts. *)
ValueAtLP == s.decoded = s.visible /\ s.capVersion = s.version
AuthorityAtLP == ~s.revoked /\ ~s.aborted /\ ~s.pending /\ ~s.poison
CorrectWorld(t) == t.body = t.visible /\ t.capVersion = t.version
    /\ ~t.revoked /\ ~t.aborted /\ ~t.pending /\ ~t.poison
BeginWriter(kind) == /\ s.lock = "none" /\ s.changes < 2 /\ ~s.pending
    /\ s' = [s EXCEPT !.lock = "writer", !.writer = "locked", !.event = kind,
        !.changes = @ + 1, !.future = Future(s.epoch), !.epoch = Odd(s.epoch),
        !.zeroSeen = @ \/ Future(s.epoch) = 0]
UpdateWriter == /\ s.lock = "writer" /\ s.writer = "locked"
    /\ s' = [s EXCEPT !.writer = "updated",
        !.version = IF s.event = "commit" THEN 2 ELSE @,
        !.pending = s.event = "commit",
        !.revoked = @ \/ s.event = "revoke",
        !.aborted = @ \/ s.event = "abort",
        !.poison = @ \/ s.event = "poison"]
UnlockWriter == /\ s.lock = "writer" /\ s.writer = "updated"
    /\ s' = [s EXCEPT !.lock = "none", !.writer = "idle", !.epoch = s.future]
(* Terminal publication can finish outside the authority lock. No capture may
   certify its pending interval. Its earlier lock acquisition invalidated all
   older witnesses before version/publication changes. *)
Publish == /\ s.pending /\ s.lock = "none"
    /\ s' = [s EXCEPT !.pending = FALSE, !.visible = 22]
CloseAdmission == /\ ~s.closed
    /\ s' = [s EXCEPT !.admission = FALSE, !.closed = TRUE]
Decode == /\ s.phase = "ready" /\ s.count < 2 /\ s.admission
    /\ s' = [s EXCEPT !.phase = IF Fault = "EarlyDecodeError" /\ DecodeKind = "error" THEN "return" ELSE "post", !.decoded = s.body,
        !.captured = FALSE, !.outcome = IF Fault = "EarlyDecodeError" /\ DecodeKind = "error" THEN "some" ELSE "none", !.nominated = FALSE,
        !.lpValueOK = FALSE, !.lpAuthorityOK = FALSE]
Post == /\ s.phase = "post"
    /\ LET valid == Stable(s.witness) /\ s.epoch = s.witness /\ ~s.poison
           raw == Fault = "RawStamp" /\ Stable(s.epoch) /\ ~s.poison
           accept == valid \/ Fault = "NoFinalCheck" \/ raw
       IN s' = [s EXCEPT !.phase = IF accept THEN "return" ELSE "capture",
           !.outcome = IF accept THEN "some" ELSE "none",
           !.nominated = accept, !.lpValueOK = ValueAtLP,
           !.lpAuthorityOK = AuthorityAtLP, !.lpChanges = s.changes,
           !.witness = IF raw THEN s.epoch ELSE @]
CaptureLock == /\ s.phase = "capture" /\ s.lock = "none"
    /\ s' = [s EXCEPT !.phase = "canonical", !.lock = "capture",
        !.future = Future(s.epoch), !.epoch = Odd(s.epoch),
        !.zeroSeen = @ \/ Future(s.epoch) = 0]
Canonical == /\ s.phase = "canonical" /\ s.lock = "capture"
    /\ LET expected == IF Fault = "WrongExpectedVersion" THEN s.version ELSE s.capVersion
           eligible == s.admission /\ ~s.pending /\ ~s.aborted /\ s.future # 0
                       /\ s.version = expected
           (* A canonical CC validator can reject independently of physical
              selection. tracked models a saved read-version entry; permissive
              models a successful verdict without that additional rejection. *)
           ccOK == (~s.revoked /\ (Policy = "permissive" \/ s.version = 1))
                   \/ Fault = "IgnoreCC"
           outcome == IF s.poison THEN "error" ELSE IF ~eligible THEN "none"
                      ELSE IF ~ccOK THEN "error" ELSE "some"
       IN s' = [s EXCEPT !.phase = "unlock", !.outcome = outcome,
           !.captured = outcome = "some", !.nominated = outcome = "some",
           !.lpValueOK = ValueAtLP, !.lpAuthorityOK = AuthorityAtLP,
           !.lpChanges = s.changes,
           !.revokedRejected = @ \/ (s.revoked /\ outcome # "some"),
           !.pendingRejected = @ \/ (s.pending /\ outcome = "none"),
           !.versionRejected = @ \/ (s.version # s.capVersion /\ outcome = "none"),
           !.gateRejected = @ \/ (~s.admission /\ outcome = "none")]
CaptureUnlock == /\ s.phase = "unlock" /\ s.lock = "capture"
    /\ s' = [s EXCEPT !.phase = "return", !.lock = "none", !.epoch = s.future,
        !.witness = IF s.outcome = "some" THEN s.future ELSE @]
(* No final stamp reload here. A certified owned result linearized at Post or
   Canonical; later changes cannot retroactively invalidate that observation.
   The next read MUST validate the saved witness anew or recertify again. *)
Return == /\ s.phase = "return"
    /\ LET accepted == s.outcome = "some" \/ Fault = "AcceptCaptureFailure"
       IN s' = [s EXCEPT !.phase = "ready", !.count = @ + 1,
           !.returned = @ + IF accepted THEN 1 ELSE 0,
           !.sound = @ /\ (~accepted \/ (s.nominated /\ s.lpValueOK)),
           !.linearizable = @ /\ (~accepted \/ possible \/ CorrectWorld(s)),
           !.authorized = @ /\ (~accepted \/ (s.nominated /\ s.lpAuthorityOK)),
           !.reportedDecodeError = @ \/ (accepted /\ DecodeKind = "error"),
           !.returnedRecert = @ \/ (accepted /\ s.captured),
           !.returnedFast = @ \/ (accepted /\ ~s.captured),
           !.returnedAfterChange = @ \/ (accepted /\ s.captured /\ s.changes > s.lpChanges /\ ~AuthorityAtLP),
           !.recertTwice = @ \/ (accepted /\ s.captured /\ s.recerts = 1),
           !.recerts = @ + IF accepted /\ s.captured THEN 1 ELSE 0,
           !.errors = @ \/ s.outcome = "error",
           !.fallbacks = @ \/ s.outcome = "none"]
Actions == (\E kind \in Events : BeginWriter(kind)) \/ UpdateWriter \/ UnlockWriter
    \/ Publish \/ CloseAdmission \/ Decode \/ Post \/ CaptureLock \/ Canonical
    \/ CaptureUnlock \/ Return
(* Independent history monitor: observe every state from Decode through Return.
   It neither enables nor suppresses any implementation transition. *)
Next == /\ Actions
    /\ possible' = IF s.phase = "ready" /\ s'.phase \in {"post", "return"}
        THEN CorrectWorld(s) \/ CorrectWorld(s')
        ELSE IF s.phase # "ready"
             THEN possible \/ CorrectWorld(s) \/ CorrectWorld(s') ELSE possible
Spec == Init /\ [][Next]_vars
AcceptedHasLinearization == s.linearizable
AcceptedValueCorrect == s.sound
AcceptedAuthorityCorrect == s.authorized
NoEpochResurrection == s.zeroSeen => s.epoch = 0
NoDecodeErrorWitness == ~s.reportedDecodeError
NoFastWitness == ~s.returnedFast
NoRecertWitness == ~s.returnedRecert
NoSecondRecertWitness == ~s.recertTwice
NoLateChangeReturnWitness == ~s.returnedAfterChange
NoTwoReadsWitness == s.returned < 2
NoRevokedRejectWitness == ~s.revokedRejected
NoPendingRejectWitness == ~s.pendingRejected
NoVersionRejectWitness == ~s.versionRejected
NoClosedGateRejectWitness == ~s.gateRejected
NoErrorWitness == ~s.errors
NoFallbackWitness == ~s.fallbacks
=============================================================================
