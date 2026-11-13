----------------------------- MODULE Semantics -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, MVCC, Change
VARIABLE s
vars == <<s>>
Stable(e) == e # 0 /\ e % 2 = 0
Init == s = [phase |-> "ready", epoch |-> 2, witness |-> 2,
    changes |-> 0, writer |-> "idle", permission |-> TRUE,
    version |-> 1, decision |-> "pending", timestamp |-> 2,
    capVersion |-> 1, body |-> 1, snapshot |-> 1,
    count |-> 0, allowed |-> FALSE, pre |-> 0, expectedAtPre |-> 0,
    permissionAtPre |-> FALSE, accepted |-> FALSE, twice |-> FALSE,
    sound |-> TRUE, preChecked |-> TRUE, rejected |-> FALSE,
    zeroSeen |-> FALSE, afterCommit |-> FALSE, refreshed |-> FALSE]
(* Independent specification of visibility, used only to record/check outcomes.
   No read/accept/capture guard calls Visible. *)
Visible == IF s.decision = "committed" /\ (~MVCC \/ s.timestamp <= s.snapshot)
           THEN 2 ELSE 1
BeginWriter == /\ s.writer = "idle" /\ s.changes < 2
    /\ s' = [s EXCEPT !.writer = "locked", !.changes = @ + 1,
        !.epoch = IF Fault = "NoOdd" THEN @ ELSE
            IF s.epoch = 0 \/ s.epoch >= 4 THEN 0 ELSE s.epoch + 1,
        !.zeroSeen = @ \/ (s.epoch = 0 \/ s.epoch >= 4)]
UpdateWriter == /\ s.writer = "locked"
    /\ s' = [s EXCEPT !.writer = "updated",
        !.version = IF Change = "commit" THEN 2 ELSE @,
        !.permission = IF Change = "revoke" THEN FALSE ELSE @]
Publish == /\ s.writer = "updated"
    /\ s' = [s EXCEPT !.writer = "published",
        !.decision = IF Change = "commit" THEN "committed" ELSE @,
        !.timestamp = IF Fault = "Backdate" THEN 1 ELSE @]
EndWriter == /\ (s.writer = "published" \/ (Fault = "ReleasePending" /\ s.writer = "updated"))
    /\ s' = [s EXCEPT !.writer = IF s.writer = "updated" THEN "late" ELSE "idle",
        !.epoch = IF Fault = "NoOdd" THEN @ ELSE
            IF s.epoch = 0 THEN IF Fault = "WrapEpoch" THEN 2 ELSE 0
            ELSE s.epoch + 1]
LatePublish == /\ s.writer = "late"
    /\ s' = [s EXCEPT !.writer = "idle", !.decision = "committed"]
(* A refresh must validate the selected version and semantic permission under
   authority. It may not relabel the old body with the current atomic epoch. *)
Capture == /\ s.phase = "ready" /\ s.writer = "idle" /\ ~s.refreshed
    /\ s.permission /\ Stable(s.epoch)
    /\ (s.version = s.capVersion \/ Fault = "LateWitness")
    /\ s' = [s EXCEPT !.witness = s.epoch, !.refreshed = TRUE]
Pre == /\ s.phase = "ready" /\ s.count < 2
    /\ LET valid == IF MVCC THEN s.permission ELSE
                    Stable(s.witness) /\ s.witness = s.epoch
           allow == valid \/ Fault = "SkipPre" \/ (MVCC /\ Fault = "SkipMVCC")
       IN s' = [s EXCEPT !.phase = "decode", !.allowed = allow,
           !.pre = s.epoch, !.expectedAtPre = Visible,
           !.permissionAtPre = s.permission,
           !.preChecked = @ /\ (~allow \/ valid)]
Post == /\ s.phase = "decode"
    /\ LET post == MVCC \/ Fault = "SkipPost" \/
                   (Stable(s.witness) /\ s.pre = s.epoch /\ s.witness = s.epoch)
           accept == s.allowed /\ post
           correct == IF MVCC THEN s.body = s.expectedAtPre /\ s.permissionAtPre
                      ELSE s.body = Visible /\ s.permission /\ s.writer = "idle"
       IN s' = [s EXCEPT !.phase = "ready", !.count = @ + 1,
           !.accepted = @ \/ accept, !.twice = @ \/ (accept /\ s.accepted),
           !.sound = @ /\ (~accept \/ correct),
           !.rejected = @ \/ ~accept,
           !.afterCommit = @ \/ (accept /\ s.decision = "committed")]
Next == BeginWriter \/ UpdateWriter \/ Publish \/ EndWriter \/ LatePublish
    \/ Capture \/ Pre \/ Post
Spec == Init /\ [][Next]_vars
AcceptedSemantics == s.sound
PreProtocol == s.preChecked
EpochNoABA == s.zeroSeen => s.epoch = 0
NoAcceptedWitness == ~s.accepted
NoTwiceWitness == ~s.twice
NoRejectWitness == ~s.rejected
NoMVCCCommitWitness == ~s.afterCommit
NoRefreshWitness == ~s.refreshed
=============================================================================
