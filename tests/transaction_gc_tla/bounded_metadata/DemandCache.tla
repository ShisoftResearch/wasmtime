--------------------------- MODULE DemandCache ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none", "ResidentMissIsAbsent", "EvictDropsTypeBinding",
  "EvictRebindsAlias", "PinAfterRetireCheck", "ReuseWithReader",
  "CacheDropReleasesOtherReaders", "EvictUsesCurrentForSnapshot",
  "PrunePinnedPredecessor", "RetireOnCacheMiss", "UnchargedPayloadClone",
  "EvictPinnedCell", "ReuseCacheGeneration"}

Keys == {1,17}
Sources == {1,2,3}
Reasons == {"active", "host", "workspace", "mvcc"}
\* Store A owns active+snapshot; store B owns host guard+suspended workspace.
Owners == [r \in Reasons |-> IF r \in {"active","mvcc"} THEN "A" ELSE "B"]
InitialPins == [r \in Reasons |-> CASE r = "mvcc" -> 1 [] r = "host" -> 3 [] OTHER -> 2]
Bindings == [s \in {"A","B"} |-> IF s = "A" THEN 1 ELSE 17]
Types == [k \in Keys |-> IF k = 1 THEN 11 ELSE 22]
Current == {2,3}
VARIABLES pc, cache, cellGeneration, aliases, types, pins, view, expected,
          leases, retired, incarnation, found, pressure, checked,
          payloads, charges, cloned, epoch, recovering
vars == <<pc,cache,cellGeneration,aliases,types,pins,view,expected,leases,
          retired,incarnation,found,pressure,checked,payloads,charges,cloned,epoch,recovering>>
Init == /\ pc = 0 /\ cache = 2 /\ cellGeneration = 1
  /\ aliases = Bindings /\ types = Types /\ pins = InitialPins
  /\ view = 0 /\ expected = 0 /\ leases = {} /\ retired = {}
  /\ incarnation = [s \in Sources |-> 1] /\ found = TRUE
  /\ pressure = FALSE /\ checked = FALSE /\ payloads = 0
  /\ charges = 0 /\ cloned = FALSE /\ epoch = 0 /\ recovering = FALSE
Held == {pins[r] : r \in Reasons} \ {0}
Live(s) == s \notin retired /\ incarnation[s] = 1

ReadWithoutInsertion ==
  /\ pc = 0 /\ pc' = 1 /\ view' = 3 /\ expected' = 3
  /\ leases' = {3} /\ charges' = 1
  /\ found' = (Fault # "ResidentMissIsAbsent")
  /\ UNCHANGED <<cache,cellGeneration,aliases,types,pins,retired,incarnation,
                  pressure,checked,payloads,cloned>>
CachePressure ==
  /\ pc = 1 /\ pc' = 2 /\ pressure' = TRUE
  /\ cache' = IF Fault = "EvictPinnedCell" THEN 3 ELSE cache
  /\ UNCHANGED <<cellGeneration,aliases,types,pins,view,expected,leases,
                  retired,incarnation,found,checked,payloads,charges,cloned>>
Release ==
  /\ pc >= 2
  /\ \E r \in Reasons :
    /\ pins[r] # 0 /\ (r # "mvcc" \/ pc >= 5)
    /\ pins' = [pins EXCEPT ![r] = 0]
  /\ UNCHANGED <<pc,cache,cellGeneration,aliases,types,view,expected,leases,
                  retired,incarnation,found,pressure,checked,payloads,charges,cloned>>
Evict ==
  /\ pc = 2 /\ cache \notin Held /\ cache \notin leases
  /\ pc' = 3 /\ cache' = 0
  /\ types' = IF Fault = "EvictDropsTypeBinding" THEN [types EXCEPT ![1] = 0] ELSE types
  /\ leases' = IF Fault = "CacheDropReleasesOtherReaders" THEN {} ELSE leases
  /\ UNCHANGED <<cellGeneration,aliases,pins,view,expected,retired,incarnation,
                  found,pressure,checked,payloads,charges,cloned>>
Reload ==
  /\ pc = 3 /\ pc' = 4 /\ cache' = 3
  /\ cellGeneration' = IF Fault = "ReuseCacheGeneration" THEN cellGeneration ELSE cellGeneration+1
  /\ aliases' = IF Fault = "EvictRebindsAlias" THEN [aliases EXCEPT !["A"] = 17] ELSE aliases
  /\ UNCHANGED <<types,pins,view,expected,leases,retired,incarnation,
                  found,pressure,checked,payloads,charges,cloned>>
SnapshotRead ==
  /\ pc = 4 /\ pc' = 5 /\ expected' = 1
  /\ view' = IF Fault = "EvictUsesCurrentForSnapshot" THEN 2 ELSE 1
  /\ leases' = {view'}
  /\ UNCHANGED <<cache,cellGeneration,aliases,types,pins,retired,incarnation,
                  found,pressure,checked,payloads,charges,cloned>>
CheckThenRelease ==
  /\ pc = 5 /\ pc' = 6 /\ view' = 0 /\ expected' = 0
  /\ leases' = {} /\ charges' = payloads /\ checked' = Live(1)
  /\ UNCHANGED <<cache,cellGeneration,aliases,types,pins,retired,incarnation,
                  found,pressure,payloads,cloned>>
AcquireChecked ==
  /\ pc = 6 /\ pc' = 7
  /\ LET permitted == checked /\ (Live(1) \/ Fault = "PinAfterRetireCheck")
     IN /\ view' = IF permitted THEN 1 ELSE 0
        /\ expected' = IF permitted THEN 1 ELSE 0
        /\ leases' = IF permitted THEN {1} ELSE {}
        /\ charges' = payloads + IF permitted THEN 1 ELSE 0
  /\ UNCHANGED <<cache,cellGeneration,aliases,types,pins,retired,incarnation,
                  found,pressure,checked,payloads,cloned>>
Finish ==
  /\ pc = 7 /\ pc' = 8 /\ view' = 0 /\ expected' = 0
  /\ leases' = {} /\ charges' = payloads
  /\ UNCHANGED <<cache,cellGeneration,aliases,types,pins,retired,incarnation,
                  found,pressure,checked,payloads,cloned>>
ClonePayload ==
  /\ pc = 1 /\ ~cloned /\ cloned' = TRUE /\ payloads' = 1
  /\ charges' = IF Fault = "UnchargedPayloadClone" THEN charges ELSE charges+1
  /\ UNCHANGED <<pc,cache,cellGeneration,aliases,types,pins,view,expected,leases,
                  retired,incarnation,found,pressure,checked>>
Retire ==
  /\ \E s \in Sources \ retired :
    /\ (s \notin Current /\ s \notin Held /\ s \notin leases)
       \/ (Fault = "PrunePinnedPredecessor" /\ s = 1)
       \/ (Fault = "RetireOnCacheMiss" /\ s \in Current /\ cache # s)
    /\ retired' = retired \cup {s}
  /\ UNCHANGED <<pc,cache,cellGeneration,aliases,types,pins,view,expected,leases,
                  incarnation,found,pressure,checked,payloads,charges,cloned>>
Reuse ==
  /\ incarnation[1] = 1
  /\ (1 \in retired /\ 1 \notin Held /\ 1 \notin leases) \/ Fault = "ReuseWithReader"
  /\ incarnation' = [incarnation EXCEPT ![1] = 2]
  /\ UNCHANGED <<pc,cache,cellGeneration,aliases,types,pins,view,expected,leases,
                  retired,found,pressure,checked,payloads,charges,cloned>>
Crash ==
  /\ epoch = 0 /\ epoch' = 1 /\ recovering' = TRUE /\ pc' = 8 /\ cache' = 0
  /\ aliases' = [s \in {"A","B"} |-> 0] /\ types' = [k \in Keys |-> 0]
  /\ pins' = [r \in Reasons |-> 0] /\ view' = 0 /\ expected' = 0
  /\ leases' = {} /\ charges' = 0 /\ payloads' = 0 /\ checked' = FALSE
  /\ found' = TRUE
  /\ UNCHANGED <<cellGeneration,retired,incarnation,pressure,cloned>>
Recover ==
  /\ recovering /\ recovering' = FALSE /\ cache' = 3 /\ cellGeneration' = 2
  /\ UNCHANGED <<pc,aliases,types,pins,view,expected,leases,retired,incarnation,
                 found,pressure,checked,payloads,charges,cloned,epoch>>
Work == ReadWithoutInsertion \/ CachePressure \/ Release \/ Evict \/ Reload
  \/ SnapshotRead \/ CheckThenRelease \/ AcquireChecked \/ Finish
  \/ ClonePayload \/ Retire \/ Reuse
Next == (Work /\ UNCHANGED <<epoch,recovering>>) \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(ReadWithoutInsertion /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(CachePressure /\ UNCHANGED <<epoch,recovering>>)
  /\ WF_vars(Release /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(Evict /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(Reload /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(SnapshotRead /\ UNCHANGED <<epoch,recovering>>)
  /\ WF_vars(CheckThenRelease /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(AcquireChecked /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(Finish /\ UNCHANGED <<epoch,recovering>>)
  /\ WF_vars(Retire /\ UNCHANGED <<epoch,recovering>>) /\ WF_vars(Recover)
TypeOK == /\ pc \in 0..8 /\ cache \in {0,2,3} /\ cellGeneration \in 1..2
  /\ aliases \in [{"A","B"} -> Keys \cup {0}] /\ types \in [Keys -> {0,11,22}]
  /\ pins \in [Reasons -> 0..3] /\ view \in 0..3 /\ expected \in 0..3
  /\ leases \subseteq Sources /\ retired \subseteq Sources
  /\ incarnation \in [Sources -> 1..2] /\ found \in BOOLEAN
  /\ pressure \in BOOLEAN /\ checked \in BOOLEAN /\ cloned \in BOOLEAN
  /\ payloads \in 0..1 /\ charges \in 0..2
  /\ epoch \in 0..1 /\ recovering \in BOOLEAN
ExistenceIndependent == found
AliasIdentityStable == epoch = 0 => aliases = Bindings
TypeIdentityStable == epoch = 0 => types = Types
ProcessStateDiscarded == epoch = 1 => aliases = [s \in {"A","B"} |-> 0] /\ types = [k \in Keys |-> 0] /\ Held = {} /\ view = 0
CacheHandleNoABA == epoch = 0 /\ cellGeneration = 1 => cache \in {0,2}
ViewsLeased == view = 0 \/ view \in leases
LeasesReadable == \A s \in Held \cup leases : Live(s)
AuthorityReadable == \A s \in Current : Live(s)
SnapshotVersionExact == view = expected
PinnedCellPreserved == pc <= 2 /\ 2 \in Held => cache = 2
ReadOnlyDoesNotInsert == pc = 1 => cache = 2
PayloadCharged == charges = payloads + IF view = 0 THEN 0 ELSE 1
AggregateBound == Cardinality({r \in Reasons : pins[r] # 0}) + charges + (IF cache = 0 THEN 0 ELSE 1) <= 7
EventuallyServed == <>(pc = 8 /\ Held = {} /\ view = 0 /\ 1 \in retired /\ cache = 3)
NoBackpressureWitness == ~pressure
NoTemporaryViewWitness == ~(pc = 1 /\ view = 3 /\ cache = 2)
=============================================================================
