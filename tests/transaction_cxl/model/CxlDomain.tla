---------------------------- MODULE CxlDomain ----------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, MaxCrashes, HealthAvailable, PlatformProtected
VARIABLE s
vars == <<s>>
Words == {"data", "commit"}
\* One bounded transaction, two independent atomic units, up to two shutdowns.
\* Each word is written once, so set membership is its exact immutable snapshot.
\* protected = accepted image in the platform-guaranteed persistence domain;
\* media is a SEPARATE physical image, allowed to lag and reorder while online.
\* One domain abstracts host/fabric/device buffers; end-to-end protection is an
\* explicit platform premise, never inferred merely from a Linux sysfs string.
Init == s = [visible |-> {}, pending |-> {}, protected |-> {}, media |-> {},
 pc |-> "data", phase |-> "online", ack |-> FALSE, crashes |-> 0,
 saved |-> {}, kind |-> "none", dsc |-> 0, baseline |-> 0,
 dirty |-> FALSE, readable |-> HealthAvailable, admitted |-> FALSE,
 rejected |-> FALSE, badAccept |-> FALSE, gpfFailed |-> FALSE,
 goodPower |-> FALSE, goodShutdown |-> FALSE, lostCache |-> FALSE]
StoreData == /\ s.phase = "online" /\ s.pc = "data"
 /\ s' = [s EXCEPT !.visible = @ \cup {"data"}, !.pc = "flushData"]
FlushData == /\ s.phase = "online" /\ s.pc = "flushData"
 /\ s' = [s EXCEPT !.pending = @ \cup {"data"}, !.pc = "fenceData"]
FenceData == /\ s.phase = "online" /\ s.pc = "fenceData"
 /\ ("data" \in s.protected \/ Fault = "skipDataFence")
 /\ s' = [s EXCEPT !.pc = "commit"]
StoreCommit == /\ s.phase = "online" /\ s.pc = "commit"
 /\ s' = [s EXCEPT !.visible = @ \cup {"commit"}, !.pc = "flushCommit"]
FlushCommit == /\ s.phase = "online" /\ s.pc = "flushCommit"
 /\ s' = [s EXCEPT !.pending = @ \cup {"commit"}, !.pc = "fenceCommit"]
FenceAck == /\ s.phase = "online" /\ s.pc = "fenceCommit"
 /\ ("commit" \in s.protected \/ Fault = "falseFenceAck")
 /\ s' = [s EXCEPT !.ack = TRUE, !.pc = "done"]
\* Arrival into protected domain; spontaneous eviction may do this without WB.
Accept(w) == /\ s.phase = "online" /\ w \in s.visible \ s.protected
 /\ s' = [s EXCEPT !.protected = @ \cup {w}, !.pending = @ \ {w}]
MediaWrite(w) == /\ s.phase = "online" /\ w \in s.protected \ s.media
 /\ s' = [s EXCEPT !.media = @ \cup {w}]
Stop(kind) == /\ s.phase = "online" /\ s.crashes < MaxCrashes
 /\ s' = [s EXCEPT !.phase = "gpf", !.crashes = @+1, !.kind = kind,
      !.saved = s.protected, !.visible = {}, !.pending = {},
      !.admitted = FALSE, !.rejected = FALSE,
      !.lostCache = @ \/ (s.visible \ s.protected # {})]
\* Actual GPF can progress word-by-word; no software per-commit GPF exists.
GPFWord(w) == /\ s.phase = "gpf" /\ w \in s.saved \ s.media
 /\ s' = [s EXCEPT !.media = @ \cup {w}]
FinishGPF == /\ s.phase = "gpf"
 /\ (s.saved \subseteq s.media \/ Fault = "falseGPFComplete"
      \/ (Fault = "shutdownIsClean" /\ s.kind = "shutdown"))
 /\ s' = [s EXCEPT !.phase = "off", !.protected = s.media,
      !.goodPower = @ \/ (s.kind = "power"),
      !.goodShutdown = @ \/ (s.kind = "shutdown")]
\* Failure may lose still-buffered accepted writes. DSC is persistent health
\* evidence; a reset increments it and clears dirty state before admission.
FailGPF == /\ s.phase = "gpf"
 /\ s' = [s EXCEPT !.phase = "reset", !.protected = s.media,
      !.dirty = TRUE, !.gpfFailed = TRUE]
Reset == /\ s.phase = "reset"
 /\ s' = [s EXCEPT !.phase = "off", !.dsc = @+1, !.dirty = FALSE]
LoseHealth == /\ s.phase = "off" /\ s.readable
 /\ s' = [s EXCEPT !.readable = FALSE]
\* Simulated loss of a claimed queue outside the true domain. Correct strict
\* admission rejects this deployment; the negative accepts sysfs alone.
UnprotectedStop == /\ ~PlatformProtected /\ Fault = "trustSysfsOnly"
 /\ s.phase = "gpf"
 /\ s' = [s EXCEPT !.phase = "off", !.protected = s.media]
Healthy == PlatformProtected /\ s.readable /\ s.dsc = s.baseline /\ ~s.dirty
AdmissionAllowed == Healthy
 \/ (Fault = "ignoreDSC" /\ PlatformProtected /\ s.readable /\ ~s.dirty)
 \/ (Fault = "trustSysfsOnly" /\ s.readable /\ s.dsc = s.baseline /\ ~s.dirty)
 \/ (Fault = "missingMeansClean" /\ PlatformProtected /\ ~s.readable
                                  /\ s.dsc = s.baseline /\ ~s.dirty)
 \/ (Fault = "rebaseline" /\ PlatformProtected /\ s.readable /\ ~s.dirty)
Reopen == /\ s.phase = "off"
 /\ IF AdmissionAllowed THEN
      s' = [s EXCEPT !.phase = "online", !.pc = "done", !.visible = s.media,
        !.protected = s.media, !.admitted = TRUE,
        !.badAccept = @ \/ ~Healthy,
        !.baseline = IF Fault = "rebaseline" THEN s.dsc ELSE @]
    ELSE s' = [s EXCEPT !.phase = "rejected", !.rejected = TRUE]
Next == StoreData \/ FlushData \/ FenceData \/ StoreCommit \/ FlushCommit \/ FenceAck
 \/ (\E w \in Words: Accept(w) \/ MediaWrite(w) \/ GPFWord(w))
 \/ (\E kind \in {"power","shutdown"}: Stop(kind))
 \/ FinishGPF \/ FailGPF \/ Reset \/ LoseHealth \/ UnprotectedStop \/ Reopen
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.visible \subseteq Words /\ s.pending \subseteq Words
 /\ s.protected \subseteq Words /\ s.media \subseteq Words
 /\ s.saved \subseteq Words /\ s.crashes \in 0..MaxCrashes
 /\ s.dsc \in 0..MaxCrashes
ProtectedOrder == s.phase = "online" /\ ~s.admitted =>
                    ("commit" \in s.protected => "data" \in s.protected)
FenceSound == s.phase = "online" /\ s.ack => Words \subseteq s.protected
CleanGPFPreserves == s.phase = "off" /\ ~s.gpfFailed /\ PlatformProtected =>
                                                       s.saved \subseteq s.media
AdmissionHealth == ~s.badAccept
RecoveredCommit == s.admitted => ("commit" \in s.media => "data" \in s.media)
RecoveredAck == s.admitted /\ s.ack => Words \subseteq s.media
NoBufferedAck == ~(s.ack /\ s.phase = "online" /\ s.media = {})
NoGoodPower == ~(s.admitted /\ s.ack /\ s.goodPower)
NoGoodShutdown == ~(s.admitted /\ s.ack /\ s.goodShutdown)
NoFailedReject == ~(s.rejected /\ s.gpfFailed /\ s.ack /\ ~(Words \subseteq s.media))
NoMissingReject == ~(s.rejected /\ ~s.readable)
NoCacheLoss == ~(s.admitted /\ s.lostCache /\ ~s.ack /\ s.media = {})
NoRepeat == ~(s.admitted /\ s.ack /\ s.crashes = 2)
=============================================================================
