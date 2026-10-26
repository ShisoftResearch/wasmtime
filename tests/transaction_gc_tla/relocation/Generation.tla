--------------------------- MODULE Generation ---------------------------
EXTENDS Naturals

\* Independent two-incarnation, two-location ABA/replay harness. The object,
\* logical version, and timestamp stay identical through a round-trip move.
\* Keeping an old destination durable makes replay structurally safe while still
\* violating conditional-publication authorization if generation is ignored.
CONSTANTS MaxCrashes, IgnoreGeneration
ASSUME /\ MaxCrashes \in 0..2 /\ IgnoreGeneration \in BOOLEAN
VARIABLES phase, mode, mapping, sourceGeneration, sourceExists,
          destinationExists, staleAccepted, crashes
vars == <<phase, mode, mapping, sourceGeneration, sourceExists,
          destinationExists, staleAccepted, crashes>>
Ref(s, g) == [segment |-> s, generation |-> g, identity |-> "object",
              version |-> 0, timestamp |-> 7]
OldExpected == Ref("source", 0)
OldDestination == Ref("destination", 0)
Init ==
    /\ phase = "original" /\ mode = "running"
    /\ mapping = OldExpected /\ sourceGeneration = 0
    /\ sourceExists = TRUE /\ destinationExists = FALSE
    /\ staleAccepted = FALSE /\ crashes = 0
PersistFirstCopy ==
    /\ mode = "running" /\ phase = "original"
    /\ destinationExists' = TRUE /\ phase' = "copied"
    /\ UNCHANGED <<mode, mapping, sourceGeneration, sourceExists,
                    staleAccepted, crashes>>
PublishFirst ==
    /\ mode = "running" /\ phase = "copied"
    /\ mapping' = OldDestination /\ phase' = "published"
    /\ UNCHANGED <<mode, sourceGeneration, sourceExists, destinationExists,
                    staleAccepted, crashes>>
RetireSource ==
    /\ mode = "running" /\ phase = "published"
    /\ phase' = "retired"
    /\ UNCHANGED <<mode, mapping, sourceGeneration, sourceExists,
                    destinationExists, staleAccepted, crashes>>
FreeSource ==
    /\ mode = "running" /\ phase = "retired"
    /\ sourceExists' = FALSE /\ phase' = "freed"
    /\ UNCHANGED <<mode, mapping, sourceGeneration, destinationExists,
                    staleAccepted, crashes>>
AdvanceGeneration ==
    /\ mode = "running" /\ phase = "freed"
    /\ sourceGeneration' = 1 /\ phase' = "advanced"
    /\ UNCHANGED <<mode, mapping, sourceExists, destinationExists,
                    staleAccepted, crashes>>
PersistReturnCopy ==
    /\ mode = "running" /\ phase = "advanced"
    /\ sourceExists' = TRUE /\ phase' = "return-copied"
    /\ UNCHANGED <<mode, mapping, sourceGeneration, destinationExists,
                    staleAccepted, crashes>>
PublishReturn ==
    /\ mode = "running" /\ phase = "return-copied"
    /\ mapping' = Ref("source", sourceGeneration) /\ phase' = "returned"
    /\ UNCHANGED <<mode, sourceGeneration, sourceExists, destinationExists,
                    staleAccepted, crashes>>
\* Durable old publication record is retried after the address round trip.
\* The witness records a successful compare against the wrong incarnation;
\* bytes still happen to agree here. No data-loss claim is made for this harness.
ReplayOldPublication ==
    /\ mode = "running" /\ phase = "returned"
    /\ mapping.segment = OldExpected.segment
    /\ mapping.version = OldExpected.version
    /\ mapping.identity = OldExpected.identity
    /\ (mapping.generation = OldExpected.generation \/ IgnoreGeneration)
    /\ staleAccepted' = (mapping.generation # OldExpected.generation)
    /\ mapping' = OldDestination /\ phase' = "replayed"
    /\ UNCHANGED <<mode, sourceGeneration, sourceExists,
                    destinationExists, crashes>>
RejectOldPublication ==
    /\ mode = "running" /\ phase = "returned" /\ ~IgnoreGeneration
    /\ mapping.generation # OldExpected.generation
    /\ phase' = "rejected"
    /\ UNCHANGED <<mode, mapping, sourceGeneration, sourceExists,
                    destinationExists, staleAccepted, crashes>>
Crash ==
    /\ mode = "running" /\ crashes < MaxCrashes
    /\ mode' = "recovery" /\ crashes' = crashes + 1
    /\ UNCHANGED <<phase, mapping, sourceGeneration, sourceExists,
                    destinationExists, staleAccepted>>
Recover ==
    /\ mode = "recovery" /\ mode' = "running"
    /\ UNCHANGED <<phase, mapping, sourceGeneration, sourceExists,
                    destinationExists, staleAccepted, crashes>>
Done == phase \in {"rejected", "replayed"} /\ mode = "running"
        /\ UNCHANGED vars
Next == PersistFirstCopy \/ PublishFirst \/ RetireSource \/ FreeSource
        \/ AdvanceGeneration \/ PersistReturnCopy \/ PublishReturn
        \/ ReplayOldPublication \/ RejectOldPublication \/ Crash \/ Recover \/ Done
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"original", "copied", "published", "retired", "freed",
                  "advanced", "return-copied", "returned", "rejected", "replayed"}
    /\ mode \in {"running", "recovery"}
    /\ mapping \in {OldExpected, OldDestination, Ref("source", 1)}
    /\ sourceGeneration \in 0..1 /\ sourceExists \in BOOLEAN
    /\ destinationExists \in BOOLEAN /\ staleAccepted \in BOOLEAN
    /\ crashes \in 0..MaxCrashes
MappingDurableComplete ==
    IF mapping.segment = "source"
    THEN sourceExists /\ mapping.generation = sourceGeneration
    ELSE destinationExists /\ mapping.generation = 0
StableIdentityAndTimestamp ==
    mapping.identity = "object" /\ mapping.version = 0 /\ mapping.timestamp = 7
NoABA == ~staleAccepted
CrashNoABA == mode = "recovery" => NoABA
=============================================================================
