---------------------------- MODULE RecoveryFloor ----------------------------
EXTENDS Naturals, Integers, FiniteSets
CONSTANTS PreBound, PostBound, Fault, Witness
VARIABLES objects, nonobjects, currentO, currentN, watermark, pre, post,
          crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
          reader, readerStamp, expectedO, expectedN, readerEpoch,
          eAnchor, eCut, lastKind, lastStamp
vars == <<objects, nonobjects, currentO, currentN, watermark, pre, post,
          crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
          reader, readerStamp, expectedO, expectedN, readerEpoch,
          eAnchor, eCut, lastKind, lastStamp>>
Max(S) == CHOOSE x \in S : \A y \in S : y <= x
ObjectMax == Max({v.ts : v \in objects})
ReadO(s) == LET eligible == {v \in objects : v.committed /\ v.ts <= s}
            IN IF eligible = {} THEN -1 ELSE
               (CHOOSE v \in eligible : v.ts = Max({u.ts : u \in eligible})).id
ReadN(s) == LET eligible == {v \in nonobjects : v.ts <= s}
            IN IF eligible = {} THEN -1 ELSE
               (CHOOSE v \in eligible : v.ts = Max({u.ts : u \in eligible})).id
ERead == IF Fault = "e-timestamp" THEN ReadO(eCut) ELSE eAnchor
Init == /\ objects = {[id |-> 0, ts |-> 0, committed |-> TRUE]}
        /\ nonobjects = {[id |-> 0, ts |-> 0]}
        /\ currentO = 0 /\ currentN = 0 /\ watermark = 0
        /\ pre = 0 /\ post = 0 /\ crashed = FALSE /\ running = TRUE
        /\ recovered = FALSE /\ oldWatermark = 0 /\ recoveryFloor = 0 /\ retainedMax = 0
        /\ reader = FALSE /\ readerStamp = 0 /\ expectedO = 0 /\ expectedN = 0
        /\ readerEpoch = 0 /\ eAnchor = -1 /\ eCut = 0
        /\ lastKind = "none" /\ lastStamp = 0
Publish(kind) ==
    LET id == pre + post + 1
        ts == watermark + 1
        writesO == kind \in {"object", "mixed"}
        writesN == kind \in {"nonobject", "mixed"}
    IN /\ running
       /\ IF crashed THEN post < PostBound ELSE pre < PreBound
       /\ kind \in {"object", "nonobject", "mixed", "orphan"}
       \* A complete orphan body reserves a timestamp but has no committed LP.
       /\ objects' = IF writesO \/ kind = "orphan"
                      THEN objects \cup {[id |-> id, ts |-> ts, committed |-> writesO]}
                      ELSE objects
       /\ nonobjects' = IF writesN THEN nonobjects \cup {[id |-> id, ts |-> ts]}
                         ELSE nonobjects
       /\ currentO' = IF writesO THEN id ELSE currentO
       /\ currentN' = IF writesN THEN id ELSE currentN
       /\ watermark' = IF kind = "orphan" THEN watermark ELSE ts
       /\ pre' = IF crashed THEN pre ELSE pre + 1
       /\ post' = IF crashed THEN post + 1 ELSE post
       /\ lastKind' = kind /\ lastStamp' = ts
       /\ UNCHANGED <<crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
                      reader, readerStamp, expectedO, expectedN, readerEpoch, eAnchor, eCut>>
Begin == /\ running /\ ~reader
         /\ reader' = TRUE /\ readerStamp' = watermark
         /\ expectedO' = currentO /\ expectedN' = currentN
         /\ readerEpoch' = IF crashed THEN 1 ELSE 0
         /\ UNCHANGED <<objects, nonobjects, currentO, currentN, watermark, pre, post,
                        crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
                        eAnchor, eCut, lastKind, lastStamp>>
Finish == /\ running /\ reader /\ reader' = FALSE
          /\ UNCHANGED <<objects, nonobjects, currentO, currentN, watermark, pre, post,
                         crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
                         readerStamp, expectedO, expectedN, readerEpoch,
                         eAnchor, eCut, lastKind, lastStamp>>
CaptureE == /\ running /\ ~crashed /\ eAnchor = -1
            /\ eAnchor' = currentO /\ eCut' = watermark
            /\ UNCHANGED <<objects, nonobjects, currentO, currentN, watermark, pre, post,
                           crashed, running, recovered, oldWatermark, recoveryFloor, retainedMax,
                           reader, readerStamp, expectedO, expectedN, readerEpoch, lastKind, lastStamp>>
Crash == /\ running /\ ~crashed /\ pre > 0
         /\ crashed' = TRUE /\ running' = FALSE /\ oldWatermark' = watermark
         /\ reader' = IF Fault = "keep-snapshots" THEN reader ELSE FALSE
         /\ UNCHANGED <<objects, nonobjects, currentO, currentN, watermark, pre, post,
                        recovered, recoveryFloor, retainedMax, readerStamp, expectedO, expectedN,
                        readerEpoch, eAnchor, eCut, lastKind, lastStamp>>
Recover ==
    LET floor == IF Fault = "zero-floor" THEN 0 ELSE ObjectMax
    IN /\ ~running
       /\ watermark' = floor /\ recoveryFloor' = floor /\ retainedMax' = ObjectMax
       /\ nonobjects' = IF Fault = "keep-nonobject-stamps" THEN nonobjects
                         ELSE {[id |-> currentN, ts |-> floor]}
       /\ running' = TRUE /\ recovered' = TRUE
       /\ UNCHANGED <<objects, currentO, currentN, pre, post, crashed, oldWatermark,
                      reader, readerStamp, expectedO, expectedN, readerEpoch,
                      eAnchor, eCut, lastKind, lastStamp>>
Next == (\E kind \in {"object", "nonobject", "mixed", "orphan"} : Publish(kind))
        \/ Begin \/ Finish \/ CaptureE \/ Crash \/ Recover \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
CurrentAgreement == running => ReadO(watermark) = currentO /\ ReadN(watermark) = currentN
SnapshotAgreement == running /\ reader =>
                     ReadO(readerStamp) = expectedO /\ ReadN(readerStamp) = expectedN
EExact == eAnchor # -1 => ERead = eAnchor /\
         \E v \in objects : v.id = eAnchor /\ v.committed
NewStampAboveRetained == recovered /\ post > 0 => lastStamp > retainedMax
NoOldReader == running /\ recovered /\ reader => readerEpoch = 1
CommittedObjectOrder == \A a, b \in objects :
                       a.committed /\ b.committed /\ a.id < b.id => a.ts < b.ts
\* This is deliberately NOT a required property of the rebased-clock variant.
DurableNumericMonotonicity == recovered => watermark >= oldWatermark
DropAndReuse == recovered /\ oldWatermark > recoveryFloor /\ post > 0 /\
               lastKind \in {"object", "mixed"} /\ lastStamp <= oldWatermark
Target == CASE Witness = "pulse-restart-mixed" ->
                 DropAndReuse /\ recoveryFloor > 0 /\ lastKind = "mixed"
                 /\ reader /\ readerEpoch = 1 /\ readerStamp = recoveryFloor
                 /\ eAnchor # -1 /\ eCut > recoveryFloor /\ EExact /\ SnapshotAgreement
            [] Witness = "nonobject-only-restart" -> DropAndReuse /\ recoveryFloor = 0
            [] Witness = "orphan-floor" -> recovered /\ recoveryFloor > oldWatermark /\
                 post > 0 /\ lastKind = "mixed" /\ CurrentAgreement
            [] Witness = "floor-drop" -> recovered /\ watermark < oldWatermark
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
