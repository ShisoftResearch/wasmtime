---------------------- MODULE ReplacementCheckpoint ----------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Fault, MaxCrashes
ASSUME /\ Fault \in {"none", "early-retire", "drop-move-tail"}
       /\ MaxCrashes \in 0..2

\* Generation 1 is already authoritative and names sources 1 and 2.
\* A committed root change removes the last root for object 2. It is a
\* NONOBJECT application record: replaying it does not replace the old object
\* directory base or eliminate the need to reconstruct that base safely.
VARIABLES generation, rootChanged, markComplete, localOmitted,
          build, pagesDurable, mode, crashes, freed,
          copyDurable, moved, moveTail, observed
vars == <<generation, rootChanged, markComplete, localOmitted,
          build, pagesDurable, mode, crashes, freed,
          copyDurable, moved, moveTail, observed>>

Init == /\ generation = 1 /\ rootChanged = FALSE /\ markComplete = FALSE
        /\ localOmitted = FALSE /\ build = 0 /\ pagesDurable = FALSE
        /\ mode = "work" /\ crashes = 0 /\ freed = {}
        /\ copyDurable = FALSE /\ moved = FALSE /\ moveTail = FALSE
        /\ observed = [readable |-> TRUE, exact |-> TRUE]

ChangeRoot ==
  /\ mode = "work" /\ ~rootChanged /\ rootChanged' = TRUE
  /\ UNCHANGED <<generation, markComplete, localOmitted, build, pagesDurable,
                 mode, crashes, freed, copyDurable, moved, moveTail, observed>>
CompleteMark ==
  /\ mode = "work" /\ rootChanged /\ ~markComplete /\ markComplete' = TRUE
  /\ UNCHANGED <<generation, rootChanged, localOmitted, build, pagesDurable,
                 mode, crashes, freed, copyDurable, moved, moveTail, observed>>
\* Logical cleanup may omit the newly dead object while physical source 2
\* remains a dependency of the STILL authoritative old checkpoint.
PruneLocal ==
  /\ mode = "work" /\ markComplete /\ ~localOmitted /\ localOmitted' = TRUE
  /\ UNCHANGED <<generation, rootChanged, markComplete, build, pagesDurable,
                 mode, crashes, freed, copyDurable, moved, moveTail, observed>>
CaptureReplacement ==
  /\ mode = "work" /\ generation = 1 /\ localOmitted /\ build = 0
  /\ build' = 1
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, pagesDurable,
                 mode, crashes, freed, copyDurable, moved, moveTail, observed>>
PersistReplacement ==
  /\ mode = "work" /\ build = 1 /\ build' = 2 /\ pagesDurable' = TRUE
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted,
                 mode, crashes, freed, copyDurable, moved, moveTail, observed>>
\* Generation 2 contains only object 1/source 1 and the closed root-change cut.
\* Atomic publication is the authority change, not receipt of its response.
PublishReplacement ==
  /\ mode = "work" /\ generation = 1 /\ build = 2 /\ pagesDurable
  /\ generation' = 2 /\ mode' = "uncertain"
  /\ UNCHANGED <<rootChanged, markComplete, localOmitted, build, pagesDurable,
                 crashes, freed, copyDurable, moved, moveTail, observed>>
Ack ==
  /\ mode = "uncertain" /\ mode' = "work"
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, crashes, freed, copyDurable, moved, moveTail, observed>>
LoseAck ==
  /\ mode = "uncertain" /\ mode' = "recovery" /\ build' = 0
  /\ localOmitted' = FALSE
  /\ UNCHANGED <<generation, rootChanged, markComplete, pagesDurable,
                 crashes, freed, copyDurable, moved, moveTail, observed>>
Crash ==
  /\ mode # "recovery" /\ crashes < MaxCrashes
  /\ mode' = "recovery" /\ crashes' = crashes + 1
  /\ build' = 0 /\ localOmitted' = FALSE
  /\ UNCHANGED <<generation, rootChanged, markComplete, pagesDurable,
                 freed, copyDurable, moved, moveTail, observed>>

\* The injected bug substitutes completed current marking/local absence for
\* replacement authority. This is the phase-ordering regression being gated.
RetireDead ==
  /\ mode = "work" /\ markComplete /\ localOmitted /\ 2 \notin freed
  /\ generation = 2 \/ Fault = "early-retire"
  /\ freed' = freed \cup {2}
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, mode, crashes, copyDurable, moved, moveTail, observed>>
CopyLive ==
  /\ mode = "work" /\ generation = 2 /\ ~copyDurable /\ 1 \notin freed
  /\ copyDurable' = TRUE
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, mode, crashes, freed, moved, moveTail, observed>>
PublishMove ==
  /\ mode = "work" /\ copyDurable /\ ~moved
  /\ moved' = TRUE /\ moveTail' = TRUE
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, mode, crashes, freed, copyDurable, observed>>
\* Mixed cleaning may free the original physical source after a durable move.
\* The checkpoint still names source 1, so recovery MUST resolve its tail first.
RetireMovedSource ==
  /\ mode = "work" /\ generation = 2 /\ moved /\ moveTail /\ 1 \notin freed
  /\ freed' = freed \cup {1}
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, mode, crashes, copyDurable, moved, moveTail, observed>>
DropMoveTail ==
  /\ Fault = "drop-move-tail" /\ mode = "work" /\ moveTail
  /\ moveTail' = FALSE
  /\ UNCHANGED <<generation, rootChanged, markComplete, localOmitted, build,
                 pagesDurable, mode, crashes, freed, copyDurable, moved, observed>>

RecoveredSources == IF generation = 1 THEN {1, 2}
                    ELSE IF moved /\ moveTail THEN {3} ELSE {1}
Available == ({1,2} \cup IF copyDurable THEN {3} ELSE {}) \ freed
RecoveredState == [readable |-> RecoveredSources \subseteq Available,
                   exact |-> generation = 1 \/ ~moved \/ moveTail]
Recover ==
  /\ mode = "recovery" /\ observed' = RecoveredState /\ mode' = "work"
  /\ localOmitted' = (generation = 2)
  /\ UNCHANGED <<generation, rootChanged, markComplete, build, pagesDurable,
                 crashes, freed, copyDurable, moved, moveTail>>
DuplicateReplay ==
  /\ mode = "work"
  /\ UNCHANGED vars

Next == ChangeRoot \/ CompleteMark \/ PruneLocal \/ CaptureReplacement
     \/ PersistReplacement \/ PublishReplacement \/ Ack \/ LoseAck \/ Crash
     \/ RetireDead \/ CopyLive \/ PublishMove \/ RetireMovedSource
     \/ DropMoveTail \/ Recover \/ DuplicateReplay
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(ChangeRoot) /\ WF_vars(CompleteMark)
  /\ WF_vars(PruneLocal) /\ WF_vars(CaptureReplacement)
  /\ WF_vars(PersistReplacement) /\ WF_vars(PublishReplacement)
  /\ WF_vars(Ack \/ LoseAck) /\ WF_vars(Recover) /\ WF_vars(RetireDead)
  /\ WF_vars(CopyLive) /\ WF_vars(PublishMove) /\ WF_vars(RetireMovedSource)

TypeOK == /\ generation \in 1..2 /\ build \in 0..2
          /\ mode \in {"work", "uncertain", "recovery"}
          /\ crashes \in 0..MaxCrashes /\ freed \subseteq {1,2}
          /\ rootChanged \in BOOLEAN /\ markComplete \in BOOLEAN
          /\ localOmitted \in BOOLEAN /\ pagesDurable \in BOOLEAN
          /\ copyDurable \in BOOLEAN /\ moved \in BOOLEAN /\ moveTail \in BOOLEAN
AuthorityDependencies == generation = 2 => pagesDurable /\ rootChanged /\ markComplete
OldBasePreserved == generation = 1 => freed = {}
MoveTailProtected == moved => moveTail /\ copyDurable /\ 3 \notin freed
DurableBaseReadable == RecoveredSources \subseteq Available
RecoveredBaseReadable == observed.readable
RecoveredMappingExact == observed.exact
\* Negatives require an actual restart (or lost-ack recovery), not only a
\* speculative pre-crash observation. Duplicate replay does not increment crashes.
CrashBaseReadable == crashes > 0 => observed.readable
EventuallyReplacement == <>(generation = 2)
EventuallyDeadRetired == <>(2 \in freed)
EventuallyMoveRetired == <>(moved /\ 1 \in freed /\ moveTail)
=============================================================================
