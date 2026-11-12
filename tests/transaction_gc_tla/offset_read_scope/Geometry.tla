----------------------------- MODULE Geometry -----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, Scenario, MaxScopes, TargetRegion, RequestStart, RequestEnd, FollowWhen
Regions == 1..2
Backends == 1..2
FixedMetadataBase == 1
Small == 2
Large == 4
InitialGeometry == [b \in Backends |-> [r \in Regions |-> Small]]
InitialBases == [b \in Backends |-> [r \in Regions |-> FixedMetadataBase]]
InitialMaps == [b \in Backends |-> [r \in Regions |-> 1]]
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "idle", scopes |-> 0, user |-> FALSE, lease |-> FALSE,
    bytes |-> FALSE, backend |-> 1, runtime |-> 1, owner |-> 1, incarnation |-> 1,
    mapped |-> InitialGeometry, published |-> InitialGeometry,
    metadataBase |-> InitialBases, mapEpoch |-> InitialMaps,
    cachedBackend |-> 0, cachedRuntime |-> 0, cachedOwner |-> 0, cachedIncarnation |-> 0,
    descriptorBackend |-> 0, descriptorRuntime |-> 0,
    requestedBackend |-> 0, requestedRuntime |-> 0,
    limits |-> [r \in Regions |-> 0], bases |-> [r \in Regions |-> 0],
    sampledMaps |-> [r \in Regions |-> 0],
    region |-> 1, start |-> 0, end |-> 1, kind |-> "prefix",
    usedMap |-> 0, lockBackend |-> 0, decisions |-> <<>>,
    backendReplaced |-> FALSE, runtimeReplaced |-> FALSE,
    relocationAttempted |-> FALSE, relocationRejected |-> FALSE]

GrowthEnabled == Scenario \in {"growth","all"}
BackendEnabled == Scenario \in {"backend","all"}
RuntimeEnabled == Scenario \in {"runtime","all"}
RelocationEnabled == Scenario = "relocation"
DescriptorMatches == s.descriptorBackend = s.requestedBackend
                     /\ s.descriptorRuntime = s.requestedRuntime
(* Backend/runtime identity binds the descriptor's source. Owner/incarnation
   alone may match a replacement backend, and is deliberately insufficient. *)
Begin == /\ s.phase \in {"idle","done"} /\ s.scopes < MaxScopes
    /\ LET reuse == IF Fault = "OwnerOnlyAdapter"
                    THEN s.cachedBackend # 0 /\ s.cachedOwner = s.owner
                         /\ s.cachedIncarnation = s.incarnation
                    ELSE IF Fault = "BackendOnlyAdapter"
                    THEN s.cachedBackend = s.backend
                    ELSE s.cachedBackend = s.backend /\ s.cachedRuntime = s.runtime
           db == IF reuse THEN s.cachedBackend ELSE s.backend
           dr == IF reuse THEN s.cachedRuntime ELSE s.runtime
       IN s' = [s EXCEPT !.phase = "sample", !.scopes = @ + 1,
           !.user = TRUE, !.lease = TRUE,
           !.requestedBackend = s.backend, !.requestedRuntime = s.runtime,
           !.descriptorBackend = db, !.descriptorRuntime = dr,
           !.cachedBackend = db, !.cachedRuntime = dr,
           !.cachedOwner = s.owner, !.cachedIncarnation = s.incarnation]
(* One fresh header sample per session. These are scalar geometry/proof facts,
   not pointers. Growth can later remap without invalidating an old prefix. *)
SampleHeader == /\ s.phase = "sample" /\ s.user /\ s.lease
    /\ s' = [s EXCEPT !.limits = s.published[s.descriptorBackend],
        !.bases = s.metadataBase[s.descriptorBackend],
        !.sampledMaps = s.mapEpoch[s.descriptorBackend],
        !.region = 1, !.start = 0, !.end = 1, !.kind = "prefix", !.phase = "lock"]
LockBytes == /\ s.phase = "lock" /\ s.user /\ s.lease /\ ~s.bytes
    /\ s' = [s EXCEPT !.bytes = TRUE, !.phase = "decide",
        !.lockBackend = s.descriptorBackend,
        !.usedMap = s.mapEpoch[s.descriptorBackend][s.region]]
(* Independent decision oracle: the requested CURRENT source, its published
   header, supported layout and COMPLETE range. No session/cached limit used. *)
PublishedLegal == /\ s.user /\ s.lease
    /\ s.requestedBackend = s.backend /\ s.requestedRuntime = s.runtime
    /\ s.metadataBase[s.backend][s.region] = FixedMetadataBase
    /\ s.start < s.end /\ s.end <= s.published[s.backend][s.region]
Decide == /\ s.phase = "decide" /\ s.bytes
    /\ LET old == s.limits[s.region]
           need == IF Fault = "StartOnly" THEN s.start >= old ELSE s.end > old
           refresh == need /\ Fault # "StaleGeometry" /\ Fault # "MappedCapacity"
           bound == IF Fault = "MappedCapacity" THEN s.mapped[s.descriptorBackend][s.region]
                    ELSE IF refresh THEN s.published[s.descriptorBackend][s.region] ELSE old
           base == IF refresh THEN s.metadataBase[s.descriptorBackend][s.region] ELSE s.bases[s.region]
           identity == IF Fault = "OwnerOnlyAdapter" THEN s.cachedOwner = s.owner /\ s.cachedIncarnation = s.incarnation
                       ELSE IF Fault = "BackendOnlyAdapter" THEN s.descriptorBackend = s.requestedBackend
                       ELSE DescriptorMatches
           inRange == s.start < s.end /\ (IF Fault = "StartOnly" THEN s.start < bound ELSE s.end <= bound)
           copy == identity /\ base = FixedMetadataBase /\ inRange
           record == [copied |-> copy, legal |-> PublishedLegal, kind |-> s.kind,
               region |-> s.region, start |-> s.start, end |-> s.end,
               oldBound |-> old, validatedBound |-> bound, refreshed |-> refresh,
               published |-> s.published[s.backend][s.region], mapped |-> s.mapped[s.backend][s.region],
               layout |-> s.metadataBase[s.backend][s.region],
               sourceBackend |-> s.descriptorBackend, currentBackend |-> s.backend,
               sourceRuntime |-> s.descriptorRuntime, currentRuntime |-> s.runtime,
               scope |-> s.scopes, owner |-> s.owner, incarnation |-> s.incarnation,
               user |-> s.user, lease |-> s.lease, byteLock |-> s.bytes,
               usedMap |-> s.usedMap, actualMap |-> s.mapEpoch[s.lockBackend][s.region],
               sampledMap |-> s.sampledMaps[s.region]]
       IN s' = [s EXCEPT !.phase = "unlock", !.decisions = Append(@,record),
           !.limits[s.region] = IF refresh THEN bound ELSE @,
           !.bases[s.region] = IF refresh THEN base ELSE @]
Unlock == /\ s.phase = "unlock" /\ s.bytes
    /\ s' = [s EXCEPT !.bytes = FALSE,
        !.phase = IF s.kind = "prefix" THEN "follow" ELSE "close"]
Follow == /\ s.phase = "follow"
    /\ (FollowWhen # "published" \/ s.published[s.backend][TargetRegion] = Large)
    /\ (FollowWhen # "mapped" \/ (s.mapped[s.backend][TargetRegion] = Large
                                  /\ s.published[s.backend][TargetRegion] = Small))
    /\ s' = [s EXCEPT !.region = TargetRegion, !.start = RequestStart,
        !.end = RequestEnd, !.kind = "target", !.phase = "lock"]
Close == /\ s.phase = "close" /\ ~s.bytes
    /\ s' = [s EXCEPT !.phase = "done", !.user = FALSE, !.lease = FALSE]
(* Supported native growth: fixed metadata/data layout offset; acquire the
   mapping writer lock, remap capacity FIRST, publish numBlocks SECOND.
   mapEpoch models a possibly changed virtual mapping base, not metadataBase. *)
MapCapacity(r) == /\ GrowthEnabled /\ ~s.bytes
    /\ s.mapped[s.backend][r] = Small
    /\ s' = [s EXCEPT !.mapped[s.backend][r] = Large, !.mapEpoch[s.backend][r] = @ + 1]
PublishGeometry(r) == /\ GrowthEnabled
    /\ (s.mapped[s.backend][r] = Large \/ Fault = "PublishBeforeMap")
    /\ s.published[s.backend][r] = Small
    /\ s' = [s EXCEPT !.published[s.backend][r] = Large]
(* Unsupported relocation is rejected rather than converted into a growth
   proof. The mutant deliberately removes that native grow restriction. *)
AttemptRelocation == /\ RelocationEnabled /\ ~s.relocationAttempted /\ ~s.bytes
    /\ s' = [s EXCEPT !.relocationAttempted = TRUE,
        !.relocationRejected = Fault # "AllowMetadataRelocation",
        !.metadataBase[s.backend][TargetRegion] = IF Fault = "AllowMetadataRelocation" THEN 2 ELSE @]
ReplaceBackend == /\ BackendEnabled /\ ~s.backendReplaced
    /\ s.phase = "done" /\ s.scopes < MaxScopes /\ ~s.user /\ ~s.lease /\ ~s.bytes
    /\ s' = [s EXCEPT !.backend = 2, !.backendReplaced = TRUE]
ReplaceRuntime == /\ RuntimeEnabled /\ ~s.runtimeReplaced
    /\ s.phase = "done" /\ s.scopes < MaxScopes /\ ~s.user /\ ~s.lease /\ ~s.bytes
    /\ s' = [s EXCEPT !.runtime = 2, !.runtimeReplaced = TRUE]
Next == Begin \/ SampleHeader \/ LockBytes \/ Decide \/ Unlock \/ Follow \/ Close
    \/ (\E r \in Regions : MapCapacity(r) \/ PublishGeometry(r))
    \/ AttemptRelocation \/ ReplaceBackend \/ ReplaceRuntime
Spec == Init /\ [][Next]_vars
DecisionSet == {s.decisions[i] : i \in 1..Len(s.decisions)}
GeometryPublishedAfterMapping == \A b \in Backends, r \in Regions :
    s.published[b][r] <= s.mapped[b][r]
MetadataBaseFixed == \A b \in Backends, r \in Regions : s.metadataBase[b][r] = FixedMetadataBase
CopiedOnlyPublished == \A d \in DecisionSet : d.copied => d.legal
CompleteExtent == \A d \in DecisionSet : d.copied => d.end <= d.validatedBound
CurrentBackendSource == \A d \in DecisionSet : d.copied => d.sourceBackend = d.currentBackend
CurrentRuntimeSource == \A d \in DecisionSet : d.copied => d.sourceRuntime = d.currentRuntime
CurrentMappingUnderLock == \A d \in DecisionSet : d.copied =>
    d.usedMap = d.actualMap /\ d.byteLock /\ d.user /\ d.lease
DecisionExact == \A d \in DecisionSet : d.copied = d.legal
LegalPublishedTargetAccepted == \A d \in DecisionSet : d.kind = "target" /\ d.legal => d.copied
NoGrowthRefreshWitness == ~\E d \in DecisionSet : d.kind = "target" /\ d.copied
    /\ d.oldBound = Small /\ d.published = Large /\ d.refreshed
NoPendingPrefixWitness == ~\E d \in DecisionSet : d.kind = "prefix" /\ d.copied
    /\ d.oldBound = Small /\ d.mapped = Large /\ d.published = Small /\ d.user /\ d.lease
    /\ d.sampledMap # d.usedMap
NoCurrentMapWitness == ~\E d \in DecisionSet : d.copied /\ d.usedMap # d.sampledMap
NoBackendRebindWitness == ~\E d \in DecisionSet : d.scope = 2 /\ d.copied
    /\ d.sourceBackend = 2 /\ d.currentBackend = 2 /\ d.owner = 1 /\ d.incarnation = 1
NoRuntimeRebindWitness == ~\E d \in DecisionSet : d.scope = 2 /\ d.copied
    /\ d.sourceRuntime = 2 /\ d.currentRuntime = 2 /\ d.sourceBackend = 1
NoRejectedExtentWitness == ~\E d \in DecisionSet : d.kind = "target" /\ ~d.legal /\ ~d.copied
NoRejectedRelocationWitness == ~s.relocationRejected
NoTwoRegionCopyWitness == ~(\E a,b \in DecisionSet : a.kind = "prefix" /\ a.region = 1
    /\ b.kind = "target" /\ b.region = 2 /\ a.copied /\ b.copied)
=============================================================================
