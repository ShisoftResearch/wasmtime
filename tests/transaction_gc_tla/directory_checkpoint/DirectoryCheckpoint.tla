----------------------- MODULE DirectoryCheckpoint -----------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Fault, MaxCrashes
ASSUME /\ MaxCrashes \in 0..2
       /\ Fault \in {"none", "early-trim", "late-cut", "provisional-cut",
            "drop-tail", "reuse-generation", "early-publish", "read-covered",
            "skip-nonobject", "skip-base-redirect", "trim-boundary",
            "omit-live", "forget-floor", "inclusive-cut", "physical-order"}
Ids == 1..3
Streams == 1..3
Slots == 1..7
Ref(p) == [slot |-> p, gen |-> 1]
Entry(i, v, p) == [id |-> i, version |-> v, source |-> Ref(p)]
Empty(i) == Entry(i, 0, 0)
EmptyMap == [i \in Ids |-> Empty(i)]
InitialEnd(s) == IF s = 1 THEN 3 ELSE IF s = 2 THEN 2 ELSE 0
\* AFTER the final closed LP; all application records in one block/stream.
Cut(s, n) == [incarnation |-> 1, region |-> 0, stream |-> s,
             block |-> s, generation |-> 1, sequence |-> 1,
             after_entry |-> n + 1, final_txid |-> n]
Cuts(committed, s) == [t \in {u \in Streams : InitialEnd(u) > 0
                                             \/ (committed /\ u = s)} |->
    Cut(t, InitialEnd(t) + IF committed /\ t = s THEN 1 ELSE 0)]
\* Physical block allocation order is deliberately NOT log sequence order.
RelBlock(n) == IF n = 1 THEN 2 ELSE IF n = 2 THEN 3 ELSE 1
RelCut(n) == [incarnation |-> 1, region |-> 0, stream |-> "relocation",
             block |-> RelBlock(n), generation |-> 1, sequence |-> n,
             after_entry |-> 2, final_txid |-> n]
NoCheckpoint == [valid |-> FALSE, directory |-> EmptyMap,
    cuts |-> Cuts(FALSE, 1), relocation |-> RelCut(2), floor |-> 3,
    stream |-> "directory", pages |-> FALSE, dependencies |-> FALSE]

VARIABLES live, appStream, appId, d, snapshot, phase, crashes, observed
vars == <<live, appStream, appId, d, snapshot, phase, crashes, observed>>
InitialMap(l) == [i \in Ids |-> IF i \in l THEN Entry(i, 1, i+3)
                                            ELSE Empty(i)]
InitialPhysical == [p \in Slots |->
    IF p <= 3 THEN [id |-> p, version |-> 1]
    ELSE IF p <= 5 THEN [id |-> p-3, version |-> 1]
    ELSE [id |-> 0, version |-> 0]]
Init ==
  /\ live \in SUBSET {1, 2} \* 3 is historical garbage, not hardcoded live.
  /\ appStream \in Streams /\ appId \in Ids
  /\ d = [current |-> InitialMap(live), app |-> "absent",
       moved |-> FALSE, moveFrom |-> Empty(1),
       physical |-> InitialPhysical, available |-> 1..5,
       generations |-> [p \in Slots |-> 1],
       relLogs |-> {1, 2}, nonobjectLogs |-> TRUE,
       checkpoint |-> NoCheckpoint, retired |-> {}, reused |-> FALSE]
  /\ snapshot = NoCheckpoint /\ phase = "idle" /\ crashes = 0
  /\ observed = [checked |-> FALSE, exact |-> TRUE, readable |-> TRUE,
       nonobjects |-> TRUE, skipped |-> TRUE, generation |-> TRUE]

Running == phase \notin {"recovery", "uncertain"}
CommittedCuts == Cuts(d.app = "committed", appStream)
Covered(s, entry, cuts) ==
  IF s \notin DOMAIN cuts THEN FALSE
  ELSE /\ cuts[s].incarnation = 1 /\ cuts[s].region = 0
       /\ cuts[s].stream = s /\ cuts[s].block = s
       /\ cuts[s].generation = 1 /\ cuts[s].sequence = 1
       /\ entry < cuts[s].after_entry
RelEnd == IF d.moved THEN 3 ELSE 2
Present(m) == {i \in Ids : m[i].version > 0}
Sources(m) == {m[i].source.slot : i \in Present(m)}
\* One provisional application transaction; its payload can precede its commit.
AppendApp ==
  /\ Running /\ d.app = "absent"
  /\ d' = [d EXCEPT !.app = "provisional", !.available = @ \cup {6},
       !.physical[6] = [id |-> appId, version |-> 2]]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>
CommitApp ==
  /\ Running /\ d.app = "provisional"
  /\ d' = [d EXCEPT !.app = "committed",
       !.current[appId] = Entry(appId, 2, 6)]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>
AbortApp ==
  /\ Running /\ d.app = "provisional"
  /\ d' = [d EXCEPT !.app = "aborted"]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>
\* Prior relocation suite owns copy/decision atomicity. This action assumes
\* durable complete copy BEFORE its committed expected-source decision.
Move ==
  /\ Running /\ ~d.moved /\ d.current[1].version > 0
  /\ d' = [d EXCEPT !.moved = TRUE, !.moveFrom = d.current[1],
       !.current[1].source = Ref(7), !.available = @ \cup {7},
       !.physical[7] = [id |-> 1, version |-> d.current[1].version],
       !.relLogs = @ \cup {3}]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>

Capture ==
  /\ phase = "idle" /\ ~d.checkpoint.valid
  /\ snapshot' = [valid |-> TRUE, directory |->
       IF Fault = "omit-live" THEN EmptyMap ELSE d.current,
       cuts |-> IF Fault = "provisional-cut" /\ d.app = "provisional"
                THEN Cuts(TRUE, appStream) ELSE CommittedCuts,
       relocation |-> RelCut(RelEnd), floor |->
          IF Fault = "forget-floor" /\ Present(d.current) = {} THEN 0 ELSE 3,
       stream |-> "directory", pages |-> FALSE, dependencies |-> FALSE]
  /\ phase' = "building"
  /\ UNCHANGED <<live, appStream, appId, d, crashes, observed>>
PersistPages ==
  /\ phase = "building" /\ ~snapshot.pages
  /\ snapshot' = [snapshot EXCEPT !.pages = TRUE]
  /\ UNCHANGED <<live, appStream, appId, d, phase, crashes, observed>>
PersistDependencies ==
  /\ phase = "building" /\ ~snapshot.dependencies
  /\ snapshot' = [snapshot EXCEPT !.dependencies = TRUE]
  /\ UNCHANGED <<live, appStream, appId, d, phase, crashes, observed>>
\* Dedicated directory stream is discoverable without reading GCRL payloads.
\* Immutable pages/cuts/sources must be durable before this atomic commit.
Publish ==
  /\ phase = "building"
  /\ (snapshot.pages /\ snapshot.dependencies) \/ Fault = "early-publish"
  /\ d' = [d EXCEPT !.checkpoint =
       IF Fault = "late-cut" THEN [snapshot EXCEPT !.cuts = CommittedCuts]
       ELSE IF Fault = "inclusive-cut" THEN
            [snapshot EXCEPT !.cuts = [s \in DOMAIN snapshot.cuts |->
              [snapshot.cuts[s] EXCEPT !.after_entry = @ + 1]]]
       ELSE snapshot]
  /\ phase' = "uncertain"
  /\ UNCHANGED <<live, appStream, appId, snapshot, crashes, observed>>
Ack ==
  /\ phase = "uncertain" /\ phase' = "done"
  /\ UNCHANGED <<live, appStream, appId, d, snapshot, crashes, observed>>
Crash ==
  /\ phase # "recovery" /\ crashes < MaxCrashes
  /\ phase' = "recovery" /\ crashes' = crashes + 1
  /\ snapshot' = NoCheckpoint
  /\ UNCHANGED <<live, appStream, appId, d, observed>>
LoseAck ==
  /\ phase = "uncertain" /\ phase' = "recovery"
  /\ snapshot' = NoCheckpoint
  /\ UNCHANGED <<live, appStream, appId, d, crashes, observed>>

Authority == d.checkpoint.valid
TailMove == Authority /\ d.moved /\ d.checkpoint.relocation.sequence < 3
TailApp == d.app = "committed" /\
    (~Authority \/ ~Covered(appStream, InitialEnd(appStream)+1, d.checkpoint.cuts))
TailSources == (IF TailMove THEN {d.moveFrom.source.slot, 7} ELSE {})
              \cup (IF Authority /\ TailApp THEN {6} ELSE {})
\* Candidate copy retirement requires a new authoritative quiescent checkpoint
\* with no uncovered copy decision. Current directory sources remain pinned.
CanTrimCopies == Authority /\ ~TailMove
Protected == Sources(d.checkpoint.directory) \cup TailSources \cup Sources(d.current)
TrimCopy(p) ==
  /\ Running /\ p \in d.available \cap (1..5)
  /\ IF Fault = "early-trim" THEN p \notin Sources(d.current)
     ELSE CanTrimCopies /\ p \notin Protected
  /\ d' = [d EXCEPT !.available = @ \ {p}, !.retired = @ \cup {p}]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>
TrimRel(k) ==
  /\ Running /\ k \in d.relLogs
  /\ IF Fault = "early-trim" THEN TRUE
     ELSE Authority /\
       IF Fault = "drop-tail" THEN TRUE
       ELSE IF Fault = "physical-order"
         THEN RelBlock(k) < d.checkpoint.relocation.block
       ELSE IF Fault = "trim-boundary"
         THEN k <= d.checkpoint.relocation.sequence
         ELSE k < d.checkpoint.relocation.sequence
  /\ d' = [d EXCEPT !.relLogs = @ \ {k}]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>
\* Reuse a retired raw-copy address. Reference comparison must include gen.
Reuse ==
  /\ Running /\ 4 \in d.retired /\ ~d.reused
  /\ d' = [d EXCEPT !.reused = TRUE, !.available = @ \cup {4},
       !.generations[4] = IF Fault = "reuse-generation" THEN @ ELSE @+1,
       !.physical[4] = [id |-> 3, version |-> 2]]
  /\ UNCHANGED <<live, appStream, appId, snapshot, phase, crashes, observed>>

ApplyMove(m, id, v, src, dst) ==
  IF m[id].version = v /\ m[id].source = src
  THEN [m EXCEPT ![id].source = dst] ELSE m
LegacyBase == [i \in Ids |-> IF i \in live THEN Entry(i, 1, i) ELSE Empty(i)]
Base == IF Authority THEN d.checkpoint.directory ELSE LegacyBase
AfterApps == IF TailApp THEN [Base EXCEPT ![appId] = Entry(appId, 2, 6)] ELSE Base
AfterMove1 == IF ~Authority /\ 1 \in d.relLogs
    THEN ApplyMove(AfterApps, 1, 1, Ref(1), Ref(4)) ELSE AfterApps
AfterMove2 == IF ~Authority /\ 2 \in d.relLogs
    THEN ApplyMove(AfterMove1, 2, 1, Ref(2), Ref(5)) ELSE AfterMove1
Recovered == IF d.moved /\ 3 \in d.relLogs /\ (~Authority \/ TailMove)
      /\ ~(Fault = "skip-base-redirect" /\ Authority /\ ~TailApp)
    THEN ApplyMove(AfterMove2, 1, d.moveFrom.version, d.moveFrom.source, Ref(7))
    ELSE AfterMove2
Readable(m) == \A i \in Present(m) :
    /\ m[i].source.slot \in d.available
    /\ m[i].source.gen = d.generations[m[i].source.slot]
    /\ d.physical[m[i].source.slot] = [id |-> i, version |-> m[i].version]
Recover ==
  /\ phase = "recovery"
  /\ observed' = [checked |-> TRUE, exact |-> Recovered = d.current,
       readable |-> Readable(Recovered) /\
          (Fault # "read-covered" \/ ~Authority \/ (1..3) \subseteq d.available),
       nonobjects |-> d.nonobjectLogs /\ ~(Fault = "skip-nonobject" /\ Authority),
       skipped |-> ~(Fault = "read-covered" /\ Authority /\ d.retired # {}),
       generation |-> (~d.reused \/ d.generations[4] # Ref(4).gen)]
  /\ phase' = IF Authority THEN "done" ELSE "idle"
  /\ UNCHANGED <<live, appStream, appId, d, snapshot, crashes>>
\* Re-delivery/recovery of the selected committed manifest is idempotent:
\* it never mutates durable base, cuts, physical data, or application state.
DuplicateRecovery ==
  /\ phase = "done" /\ phase' = "recovery"
  /\ UNCHANGED <<live, appStream, appId, d, snapshot, crashes, observed>>

Trim == (\E p \in Slots : TrimCopy(p)) \/ (\E k \in 1..3 : TrimRel(k))
ResolveApp == CommitApp \/ AbortApp
Next == AppendApp \/ ResolveApp \/ Move \/ Capture \/ PersistPages
     \/ PersistDependencies \/ Publish \/ Ack \/ Crash \/ LoseAck \/ Recover
     \/ DuplicateRecovery \/ Trim \/ Reuse
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(AppendApp) /\ WF_vars(ResolveApp)
  /\ WF_vars(Move) /\ WF_vars(Capture) /\ WF_vars(PersistPages)
  /\ WF_vars(PersistDependencies) /\ WF_vars(Publish)
  /\ WF_vars(Ack \/ LoseAck) /\ WF_vars(Recover) /\ SF_vars(Trim)

TypeOK == /\ live \subseteq {1,2} /\ appStream \in Streams /\ appId \in Ids
  /\ phase \in {"idle", "building", "uncertain", "done", "recovery"}
  /\ d.app \in {"absent", "provisional", "committed", "aborted"}
  /\ d.available \subseteq Slots /\ d.relLogs \subseteq 1..3
  /\ d.retired \subseteq 1..5 /\ crashes \in 0..MaxCrashes
  /\ d.generations \in [Slots -> 1..2]
CheckpointDependencies == Authority =>
  d.checkpoint.pages /\ d.checkpoint.dependencies /\ d.checkpoint.stream = "directory"
NoEarlyTrim == (d.retired # {} \/ ~({1,2} \subseteq d.relLogs)) => Authority
TailRetained == /\ TailMove => 3 \in d.relLogs
                /\ TailSources \subseteq d.available
BoundaryRetained == Authority => d.checkpoint.relocation.sequence \in d.relLogs
NonobjectRetained == d.nonobjectLogs /\ observed.nonobjects
RecoveryExact == observed.exact
RecoveryReadable == observed.readable
SkipCoveredBeforeRead == observed.skipped
GenerationSafe == (~d.reused \/ d.generations[4] = 2) /\ observed.generation
AllocationFloor == Authority => d.checkpoint.floor = 3
\* This compares the always-available reference oracle with actual durable
\* replay, including when a response was lost; it is not a transition guard.
DurableRecoveryExact == Recovered = d.current
DurableRecoveryReadable == Readable(Recovered)
EventuallyPublished == <>Authority
EventuallyCoveredTrim == <>(Authority /\ 1 \notin d.relLogs)
=============================================================================
