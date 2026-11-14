---------------------------- MODULE CxlDomain ----------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, MaxCrashes, HealthAvailable, PlatformProtected
VARIABLE s
vars == <<s>>
TxWords == {"data", "commit"}
Words == TxWords \cup {"cached"}
\* One bounded transaction, two transaction units plus an unrelated cached unit, up to two shutdowns.
\* Each word is written once, so set membership is its exact immutable snapshot.
\* protected = accepted image in the platform-guaranteed persistence domain;
\* media is a SEPARATE physical image, allowed to lag and reorder while online.
\* One domain abstracts host/fabric/device buffers; end-to-end protection is an
\* explicit platform premise, never inferred merely from a Linux sysfs string.
Init == s = [visible |-> {}, pending |-> {}, ntPending |-> {}, ntIssued |-> {}, wbIssued |-> {}, protected |-> {}, media |-> {},
 pc |-> "data", phase |-> "online", ack |-> FALSE, crashes |-> 0,
 saved |-> {}, kind |-> "none", dsc |-> 0, baseline |-> 0,
 dirty |-> FALSE, readable |-> HealthAvailable, admitted |-> FALSE,
 rejected |-> FALSE, badAccept |-> FALSE, gpfFailed |-> FALSE,
 goodPower |-> FALSE, goodShutdown |-> FALSE, lostCache |-> FALSE]
StoreData == /\ s.phase = "online" /\ s.pc = "data"
 /\ s' = [s EXCEPT !.visible = @ \cup {"data"}, !.pc = "flushData"]
\* NT stores enqueue exact atomic-word snapshots in volatile write-combining
\* buffers. They do not CLWB, touch media, or initiate GPF. This bounded model
\* writes each word once; overlapping versions belong to Concurrency.tla.
NTStoreData == /\ s.phase = "online" /\ s.pc = "data"
 /\ s' = [s EXCEPT !.visible = @ \cup {"data"},
      !.ntPending = @ \cup {"data"}, !.ntIssued = @ \cup {"data"},
      !.pc = "fenceData"]
FlushData == /\ s.phase = "online" /\ s.pc = "flushData"
 /\ s' = [s EXCEPT !.pending = @ \cup {"data"}, !.wbIssued = @ \cup {"data"}, !.pc = "fenceData"]
FenceData == /\ s.phase = "online" /\ s.pc = "fenceData"
 /\ ("data" \in s.protected \/ Fault = "skipDataFence")
 /\ s' = [s EXCEPT !.pc = "commit"]
StoreCommit == /\ s.phase = "online" /\ s.pc = "commit"
 /\ s' = [s EXCEPT !.visible = @ \cup {"commit"}, !.pc = "flushCommit"]
NTStoreCommit == /\ s.phase = "online" /\ s.pc = "commit"
 /\ s' = [s EXCEPT !.visible = @ \cup {"commit"},
      !.ntPending = @ \cup {"commit"}, !.ntIssued = @ \cup {"commit"},
      !.pc = "fenceCommit"]
FlushCommit == /\ s.phase = "online" /\ s.pc = "flushCommit"
 /\ s' = [s EXCEPT !.pending = @ \cup {"commit"}, !.wbIssued = @ \cup {"commit"}, !.pc = "fenceCommit"]
FenceAck == /\ s.phase = "online" /\ s.pc = "fenceCommit"
 /\ ("commit" \in s.protected \/ Fault = "falseFenceAck"
      \/ (Fault = "ignoreNTFence" /\ "commit" \in s.ntPending))
 /\ s' = [s EXCEPT !.ack = TRUE, !.pc = "done"]
\* Fence completion above waits for preceding WB/NT acceptance, not media.
\* Acceptance can happen before the fence. Cached spontaneous eviction remains
\* an independent action: the fence NEVER promotes all visible cached stores.
NTAccept(w) == /\ s.phase = "online" /\ w \in s.ntPending
 /\ s' = [s EXCEPT !.protected = @ \cup {w}, !.ntPending = @ \ {w}]
\* Arrival into protected domain; spontaneous eviction may do this without WB.
Accept(w) == /\ s.phase = "online" /\ w \in (s.visible \ s.protected) \ s.ntIssued
 /\ s' = [s EXCEPT !.protected = @ \cup {w}, !.pending = @ \ {w}]
MediaWrite(w) == /\ s.phase = "online" /\ w \in s.protected \ s.media
 /\ s' = [s EXCEPT !.media = @ \cup {w}]
Stop(kind) == /\ s.phase = "online" /\ s.crashes < MaxCrashes
 /\ s' = [s EXCEPT !.phase = "gpf", !.crashes = @+1, !.kind = kind,
      !.saved = s.protected, !.visible = {}, !.pending = {}, !.ntPending = {},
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
\* Unrelated ordinary store: a fence must not require or force its eviction.
StoreCached == /\ s.phase = "online" /\ "cached" \notin s.visible
 /\ s' = [s EXCEPT !.visible = @ \cup {"cached"}]
Next == StoreCached \/ NTStoreData \/ NTStoreCommit \/ StoreData \/ FlushData \/ FenceData \/ StoreCommit \/ FlushCommit \/ FenceAck
 \/ (\E w \in Words: Accept(w) \/ NTAccept(w) \/ MediaWrite(w) \/ GPFWord(w))
 \/ (\E kind \in {"power","shutdown"}: Stop(kind))
 \/ FinishGPF \/ FailGPF \/ Reset \/ LoseHealth \/ UnprotectedStop \/ Reopen
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.visible \subseteq Words /\ s.pending \subseteq Words
 /\ s.ntPending \subseteq s.ntIssued /\ s.ntIssued \subseteq Words
 /\ s.wbIssued \subseteq Words /\ s.ntPending \cap s.protected = {}
 /\ s.protected \subseteq Words /\ s.media \subseteq Words
 /\ s.saved \subseteq Words /\ s.crashes \in 0..MaxCrashes
 /\ s.dsc \in 0..MaxCrashes
ProtectedOrder == s.phase = "online" /\ ~s.admitted =>
                    ("commit" \in s.protected => "data" \in s.protected)
FenceSound == s.phase = "online" /\ s.ack => TxWords \subseteq s.protected
CleanGPFPreserves == s.phase = "off" /\ ~s.gpfFailed /\ PlatformProtected =>
                                                       s.saved \subseteq s.media
AdmissionHealth == ~s.badAccept
RecoveredCommit == s.admitted => ("commit" \in s.media => "data" \in s.media)
RecoveredAck == s.admitted /\ s.ack => TxWords \subseteq s.media
NoBufferedAck == ~(s.ack /\ s.phase = "online" /\ s.media = {})
NoGoodPower == ~(s.admitted /\ s.ack /\ s.goodPower)
NoGoodShutdown == ~(s.admitted /\ s.ack /\ s.goodShutdown)
NoFailedReject == ~(s.rejected /\ s.gpfFailed /\ s.ack /\ ~(TxWords \subseteq s.media))
NoMissingReject == ~(s.rejected /\ ~s.readable)
NoCacheLoss == ~(s.admitted /\ s.lostCache /\ ~s.ack /\ s.media = {})
NoRepeat == ~(s.admitted /\ s.ack /\ s.crashes = 2)
NoNTBufferedAck == ~(s.ack /\ s.phase = "online" /\ s.ntIssued = TxWords
                        /\ s.wbIssued = {} /\ s.media = {})
NoNTRecovery == ~(s.admitted /\ s.ack /\ s.goodPower
                   /\ s.ntIssued = TxWords /\ s.wbIssued = {})
NoNTPendingLoss == ~(s.admitted /\ s.lostCache /\ ~s.ack
                      /\ s.ntIssued = {"data"} /\ s.wbIssued = {} /\ s.media = {})
NoNTFenceLeavesCached == ~(s.phase = "online" /\ s.ack
 /\ s.ntIssued = TxWords /\ s.wbIssued = {}
 /\ "cached" \in s.visible /\ "cached" \notin s.protected)
=============================================================================
