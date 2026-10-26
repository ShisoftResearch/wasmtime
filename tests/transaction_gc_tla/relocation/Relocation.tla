--------------------------- MODULE Relocation ---------------------------
EXTENDS Naturals, FiniteSets

\* Standalone protocol abstraction, not the Rust implementation. A location is
\* (segment, generation, version-offset). Old versions in a segment are immutable.
\* The single object's logical version and timestamp are distinct from location.
CONSTANTS Words, MaxCrashes, AllowUpdate, AllowPins, Fault
ASSUME /\ Words \in 1..3 /\ MaxCrashes \in 0..2
       /\ AllowUpdate \in BOOLEAN /\ AllowPins \in BOOLEAN
       /\ Fault \in {"none", "early-retire", "ignore-reader", "ignore-epoch",
                     "ignore-recovery", "stale-version", "incomplete-copy",
                     "timestamp", "reuse-generation"}

PinKinds == {"reader", "epoch", "recovery"}
Stamp(v) == IF v = 0 THEN 7 ELSE 11
Ref(seg, gen, v) == [segment |-> seg, generation |-> gen, version |-> v,
                     identity |-> "object", timestamp |-> Stamp(v)]

VARIABLES phase, mode, mapping, latest, expected, data,
          copied, persisted, pins, sourceExists, sourceGeneration,
          sourceOther, crashes
vars == <<phase, mode, mapping, latest, expected, data, copied, persisted,
          pins, sourceExists, sourceGeneration, sourceOther, crashes>>

Phases == {"idle", "copy", "ready", "published", "retired", "freed",
           "advanced", "reused"}
Modes == {"running", "unknown", "recovery"}
Init ==
    /\ phase = "idle" /\ mode = "running"
    /\ mapping = Ref("source", 0, 0) /\ latest = 0
    /\ expected = mapping /\ data = mapping
    /\ copied = 0 /\ persisted = 0
    /\ pins \in (IF AllowPins THEN SUBSET PinKinds ELSE {{}})
    /\ sourceExists = TRUE /\ sourceGeneration = 0 /\ sourceOther = FALSE
    /\ crashes = 0

BeginCopy ==
    /\ mode = "running" /\ phase = "idle"
    /\ expected' = mapping /\ data' = mapping
    /\ copied' = 0 /\ persisted' = 0 /\ phase' = "copy"
    /\ UNCHANGED <<mode, mapping, latest, pins, sourceExists,
                    sourceGeneration, sourceOther, crashes>>

\* Each CopyWord is bounded by one word. Flush may persist a partial copy.
CopyWord ==
    /\ mode = "running" /\ phase = "copy" /\ copied < Words
    /\ sourceExists /\ ~sourceOther
    /\ sourceGeneration = expected.generation
    /\ copied' = copied + 1
    /\ UNCHANGED <<phase, mode, mapping, latest, expected, data, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
Flush ==
    /\ mode = "running" /\ phase = "copy" /\ persisted < copied
    /\ persisted' = copied
    /\ UNCHANGED <<phase, mode, mapping, latest, expected, data, copied,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
SealCopy ==
    /\ mode = "running" /\ phase = "copy"
    /\ (persisted = Words \/ (Fault = "incomplete-copy" /\ persisted < Words))
    /\ phase' = "ready"
    /\ UNCHANGED <<mode, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>

\* One interfering committed application update appends a new immutable record
\* in the same segment at version-offset 1. The old record is retained for pins
\* and the in-flight copy. Persisting its record and mapping is abstracted atomic.
ApplicationUpdate ==
    /\ AllowUpdate /\ mode = "running" /\ latest = 0
    /\ phase \in {"idle", "copy", "ready"}
    /\ sourceExists /\ ~sourceOther
    /\ latest' = 1 /\ mapping' = Ref("source", sourceGeneration, 1)
    /\ UNCHANGED <<phase, mode, expected, data, copied, persisted, pins,
                    sourceExists, sourceGeneration, sourceOther, crashes>>

Submit ==
    /\ mode = "running" /\ phase = "ready"
    /\ mode' = "unknown"
    /\ UNCHANGED <<phase, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
ExpectedMatches ==
    /\ mapping.segment = expected.segment
    /\ mapping.generation = expected.generation
    /\ mapping.identity = expected.identity
    /\ (mapping.version = expected.version \/ Fault = "stale-version")
    /\ sourceGeneration = expected.generation

\* Conditional publication is the atomic durable commit boundary, AFTER data
\* flush. The acknowledgement is separate, so a crash can lose the outcome.
Publish ==
    /\ mode = "unknown" /\ phase = "ready" /\ ExpectedMatches
    /\ mapping' = [data EXCEPT !.segment = "destination", !.generation = 0,
                     !.timestamp = IF Fault = "timestamp"
                                   THEN data.timestamp + 1 ELSE data.timestamp]
    /\ phase' = "published"
    /\ UNCHANGED <<mode, latest, expected, data, copied, persisted, pins,
                    sourceExists, sourceGeneration, sourceOther, crashes>>
Reject ==
    /\ mode = "unknown" /\ phase = "ready" /\ ~ExpectedMatches
    /\ phase' = "idle" /\ mode' = "running"
    /\ UNCHANGED <<mapping, latest, expected, data, copied, persisted, pins,
                    sourceExists, sourceGeneration, sourceOther, crashes>>
\* Replay/read-back resolves a known noncommit or a successful lost ack.
\* Uncommitted cancellation is disabled in the progress spec: otherwise fair
\* cancellation can win every publication attempt indefinitely.
ResolveNoncommit ==
    /\ mode = "unknown" /\ phase = "ready"
    /\ mode' = "running"
    /\ UNCHANGED <<phase, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
Acknowledge ==
    /\ mode = "unknown" /\ phase = "published"
    /\ mode' = "running"
    /\ UNCHANGED <<phase, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
ReleasePin ==
    /\ mode = "running" /\ pins # {}
    /\ \E p \in pins : pins' = pins \ {p}
    /\ UNCHANGED <<phase, mode, mapping, latest, expected, data, copied,
                    persisted, sourceExists, sourceGeneration, sourceOther, crashes>>
BlockingPins ==
    IF Fault = "ignore-reader" THEN pins \ {"reader"}
    ELSE IF Fault = "ignore-epoch" THEN pins \ {"epoch"}
    ELSE IF Fault = "ignore-recovery" THEN pins \ {"recovery"}
    ELSE pins

\* Commit retirement evidence first; physical deletion is a separate crash point.
Retire ==
    /\ mode = "running" /\ BlockingPins = {}
    /\ ((phase = "published" /\ mapping.segment = "destination")
        \/ (Fault = "early-retire" /\ phase = "ready"))
    /\ phase' = "retired"
    /\ UNCHANGED <<mode, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
FreeSource ==
    /\ mode = "running" /\ phase = "retired"
    /\ sourceExists' = FALSE /\ phase' = "freed"
    /\ UNCHANGED <<mode, mapping, latest, expected, data, copied, persisted,
                    pins, sourceGeneration, sourceOther, crashes>>
AdvanceGeneration ==
    /\ mode = "running" /\ phase = "freed"
    /\ sourceGeneration' = sourceGeneration + 1 /\ phase' = "advanced"
    /\ UNCHANGED <<mode, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceOther, crashes>>
Reuse ==
    /\ mode = "running"
    /\ (phase = "advanced" \/ (Fault = "reuse-generation" /\ phase = "freed"))
    /\ sourceExists' = TRUE /\ sourceOther' = TRUE /\ phase' = "reused"
    /\ UNCHANGED <<mode, mapping, latest, expected, data, copied, persisted,
                    pins, sourceGeneration, crashes>>
Crash ==
    /\ mode # "recovery" /\ crashes < MaxCrashes
    /\ mode' = "recovery" /\ crashes' = crashes + 1
    /\ copied' = persisted /\ pins' = pins \ {"reader"}
    /\ UNCHANGED <<phase, mapping, latest, expected, data, persisted,
                    sourceExists, sourceGeneration, sourceOther>>
Recover ==
    /\ mode = "recovery" /\ mode' = "running"
    /\ UNCHANGED <<phase, mapping, latest, expected, data, copied, persisted,
                    pins, sourceExists, sourceGeneration, sourceOther, crashes>>
Done == phase = "reused" /\ mode = "running" /\ UNCHANGED vars

CoreNext == BeginCopy \/ CopyWord \/ Flush \/ SealCopy \/ ApplicationUpdate
            \/ Submit \/ Publish \/ Reject \/ Acknowledge \/ ReleasePin
            \/ Retire \/ FreeSource \/ AdvanceGeneration \/ Reuse
            \/ Crash \/ Recover \/ Done
Next == CoreNext \/ ResolveNoncommit
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in Phases /\ mode \in Modes /\ latest \in 0..1
    /\ mapping \in [segment : {"source", "destination"}, generation : 0..1,
                     version : 0..1, identity : {"object"}, timestamp : {7,8,11,12}]
    /\ expected \in {Ref("source", 0, 0), Ref("source", 0, 1)}
    /\ data = expected
    /\ copied \in 0..Words /\ persisted \in 0..Words /\ persisted <= copied
    /\ pins \subseteq PinKinds /\ sourceExists \in BOOLEAN
    /\ sourceGeneration \in 0..1 /\ sourceOther \in BOOLEAN
    /\ crashes \in 0..MaxCrashes
MappingDurableComplete ==
    IF mapping.segment = "source"
    THEN sourceExists /\ ~sourceOther /\ mapping.generation = sourceGeneration
         /\ mapping.version <= latest
    ELSE persisted = Words /\ mapping.generation = 0
         /\ mapping.version = data.version /\ mapping.identity = data.identity
NeededSourceNeverFreed ==
    (mapping.segment = "source" \/ pins # {}) => (sourceExists /\ ~sourceOther)
RetirementAuthorized ==
    phase \in {"retired", "freed", "advanced", "reused"}
    => (mapping.segment = "destination" /\ pins = {})
StableIdentity == mapping.identity = "object" /\ data.identity = "object"
LatestVersionPreserved == mapping.version = latest
LogicalTimestampPreserved == mapping.timestamp = Stamp(mapping.version)
GenerationBeforeReuse == phase = "reused" => sourceGeneration = 1
\* Crash-only variants deliberately let a faulty operation run to its crash
\* boundary, so negative controls test restart-visible safety, not just live RAM.
CrashMappingDurable == mode = "recovery" => MappingDurableComplete
CrashPinsSafe == mode = "recovery" => NeededSourceNeverFreed
CrashLatestVersion == mode = "recovery" => LatestVersionPreserved

\* Separate liveness contract: no pins/updates by config, at most MaxCrashes,
\* fair maintenance/recovery, and no infinitely failing storage commits.
ProgressSpec == Init /\ [][CoreNext]_vars
    /\ WF_vars(BeginCopy) /\ WF_vars(CopyWord) /\ WF_vars(Flush)
    /\ WF_vars(SealCopy) /\ WF_vars(Submit) /\ WF_vars(Publish)
    /\ WF_vars(Acknowledge) /\ WF_vars(Retire) /\ WF_vars(FreeSource)
    /\ WF_vars(AdvanceGeneration) /\ WF_vars(Reuse) /\ WF_vars(Recover)
EventuallyReused == <> (phase = "reused" /\ sourceGeneration = 1)
=============================================================================
