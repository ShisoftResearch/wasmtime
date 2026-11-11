----------------------- MODULE TracePreparation -----------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANTS Fault, Goal, Collector, Addressing, MVCC, Capacity, BadInput, TailInput
VARIABLE s
vars == <<s>>
Ids == {1,2,3}
E == {1,2}
InitialKey(i) == [store |-> 1, authority |-> 0, region |-> 0,
                 location |-> i, mapping |-> 0, generation |-> 1, version |-> 0,
                 origin |-> 0]
InitialKeys == [i \in Ids |-> InitialKey(i)]
Key(i) == [s.keys[i] EXCEPT !.store = s.store, !.authority = s.authority]
Keys == [i \in Ids |-> Key(i)]
Smallest(xs) == CHOOSE i \in xs : \A j \in xs : i <= j
Open == Collector = "Parallel" /\ s.phase \in {"Trace","Ready","Published","Marked"}
CanWrite == Open \/ (Fault = "CommitAfterCheck" /\ s.phase = "Roots")
Needed == E \cup {i \in Ids : s.keys[i].version # 0}
Invalid == IF BadInput THEN {2} ELSE {}
InvalidCurrent == {i \in Invalid : s.keys[i].version = 0}
Outstanding == Cardinality(s.cached) +
    (IF s.phase = "Trace" /\ s.part = 1 /\ s.cursor \notin s.cached THEN 1 ELSE 0)
InF == s.phase \in {"Reconcile","Roots","Sealed","Done"}
Match(i) ==
    /\ (s.binding = 0 \/ Fault = "IgnoreBinding")
    /\ (s.memo[i].key.store = s.store \/ Fault = "IgnoreStore")
    /\ (s.memo[i].key.authority = s.authority \/ Fault = "IgnoreAuthority")
    /\ (s.memo[i].key.region = s.fkeys[i].region \/ Fault = "IgnoreRegion")
    /\ (s.memo[i].key.mapping = s.fkeys[i].mapping \/ Fault = "IgnoreMapping")
    /\ (s.memo[i].key.location = s.fkeys[i].location \/ Fault = "IgnorePhysical")
    /\ (s.memo[i].key.generation = s.fkeys[i].generation \/ Fault = "IgnorePhysical")
    /\ (s.memo[i].key.version = s.fkeys[i].version \/ Fault = "IgnoreVersion")
    /\ (s.memo[i].key.origin = s.fkeys[i].origin \/ Fault = "IgnoreOrigin")

Init == s = [phase |-> "Trace", keys |-> InitialKeys,
    store |-> 1, authority |-> 0, binding |-> 0, tailRevision |-> 0, frontier |-> 0, runtimeRoots |-> {1},
    commits |-> 0, moved |-> FALSE, regionChanged |-> FALSE,
    originChanged |-> FALSE, mappingChanged |-> FALSE, admissionConflict |-> FALSE, rootChanged |-> FALSE,
    pinned |-> TRUE, joined |-> FALSE, selectedE |-> FALSE,
    cursor |-> 1, part |-> 0, cached |-> {}, prepReads |-> {},
    memo |-> [i \in Ids |-> [key |-> InitialKey(i), full |-> FALSE]],
    attempts |-> 1, lastWork |-> 0, capMiss |-> FALSE, prepError |-> FALSE,
    fkeys |-> InitialKeys, ffrontier |-> 0, keep |-> {}, todo |-> {},
    installed |-> {}, used |-> {}, fallback |-> {},
    badUse |-> FALSE, usedWithoutJoin |-> FALSE, bypassedAdmission |-> FALSE,
    stale |-> FALSE, overlap |-> FALSE, rejectedRoot |-> FALSE,
    retired |-> {}, sealed |-> FALSE, crashed |-> FALSE,
    recovered |-> FALSE, crashPhase |-> "", lostAck |-> FALSE, recoveredRetirement |-> FALSE]

(* Each preparation unit represents a bounded validation segment. The native
   prototype may call the synchronous validator instead: no byte bound follows
   from this abstraction. A receipt certifies ALL materialization checks. *)
Prepare == /\ s.phase = "Trace" /\ s.cursor <= 2
           /\ LET i == s.cursor
                  done == s.part = 1
                  room == Cardinality(s.cached) < Capacity \/ Fault = "UnboundedCache"
                  eligible == Collector = "Parallel" /\ ~s.recovered
                              /\ (~TailInput \/ i # 1 \/ Fault = "ActiveTail")
                  valid == i \notin Invalid \/ Fault = "InvalidReceipt"
                  early == Fault = "PartialReceipt" /\ ~done
                  add == valid /\ (done \/ early)
              IN IF eligible /\ room
                 THEN s' = [s EXCEPT
                  !.cached = IF add THEN @ \cup {i} ELSE @,
                  !.prepReads = @ \cup {i},
                  !.memo[i] = IF add /\ i \notin s.cached
                               THEN [key |-> InitialKey(i), full |-> done]
                               ELSE @,
                  !.cursor = IF done THEN @ + 1 ELSE @,
                  !.part = IF done THEN 0 ELSE 1,
                  !.lastWork = 1,
                  !.prepError = @ \/ (done /\ ~valid)]
                 ELSE s' = [s EXCEPT !.cursor = @ + 1, !.part = 0,
                  !.lastWork = 0, !.capMiss = @ \/ (eligible /\ ~room)]
FinishTrace == /\ s.phase = "Trace" /\ s.cursor = 3
               /\ s' = [s EXCEPT !.phase = "Ready", !.joined = TRUE]
PublishE == /\ s.phase = "Ready"
            /\ s' = [s EXCEPT !.phase = "Published", !.selectedE = TRUE]
AckE == /\ s.phase = "Published"
        /\ s' = [s EXCEPT !.phase = "Marked"]

(* A commit can change a source or create an F-delta survivor. Anonymous and
   unrelated commits advance the frontier without changing memo eligibility. *)
Commit == /\ CanWrite /\ s.commits < 2
          /\ \E i \in {0,1,2,3} :
               s' = [s EXCEPT !.commits = @ + 1, !.frontier = @ + 1,
                    !.keys = IF i = 0 THEN @ ELSE
                              [@ EXCEPT ![i].version = @ + 1],
                    !.overlap = @ \/ s.phase = "Trace"]
Relocate == /\ Open /\ ~s.moved
            /\ s' = [s EXCEPT !.moved = TRUE,
                      !.keys[2].location = 4, !.keys[2].generation = 2]
ChangeRegion == /\ Open /\ ~s.regionChanged
                /\ s' = [s EXCEPT !.regionChanged = TRUE, !.keys[2].region = 1]
ChangeOrigin == /\ Open /\ ~s.originChanged
                /\ s' = [s EXCEPT !.originChanged = TRUE, !.keys[2].origin = 1]
ChangeAuthority == /\ Open /\ s.authority = 0
                   /\ s' = [s EXCEPT !.authority = 1]
ChangeStore == /\ Open /\ s.phase # "Trace" /\ s.store = 1
               /\ s' = [s EXCEPT !.store = 2]
ExposeRoot == /\ Open /\ ~s.rootChanged
              /\ s' = [s EXCEPT !.rootChanged = TRUE, !.runtimeRoots = {1,3}]

ChangeMapping == /\ Open /\ ~s.mappingChanged
                 /\ s' = [s EXCEPT !.mappingChanged = TRUE, !.keys[2].mapping = 1]
ChangeSlot == /\ Open /\ ~s.admissionConflict
              /\ s' = [s EXCEPT !.admissionConflict = TRUE]

ChangeBinding == /\ Open /\ s.phase = "Marked" /\ s.binding = 0
                 /\ s' = [s EXCEPT !.binding = 1]
AppendTail == /\ Open /\ TailInput /\ s.tailRevision = 0
              /\ s' = [s EXCEPT !.tailRevision = 1]

CaptureF == /\ s.phase = "Marked"
            /\ s' = [s EXCEPT !.phase = "Reconcile",
                !.fkeys = IF Fault = "UseECensus" THEN InitialKeys ELSE Keys,
                !.ffrontier = s.frontier,
                !.keep = IF Fault = "UseECensus" THEN E ELSE Needed,
                !.todo = IF Fault = "UseECensus" THEN E ELSE Needed]
Reconcile == /\ s.phase = "Reconcile" /\ s.todo # {}
             /\ LET i == Smallest(s.todo)
                    hit == i \in s.cached /\ Match(i)
                    good == i \notin InvalidCurrent
                    conflict == s.admissionConflict /\ i = 2
                    allowed == ~conflict \/ (hit /\ Fault = "SkipAdmission")
                    success == (hit \/ good) /\ allowed
                IN s' = [s EXCEPT
                    !.todo = @ \ {i},
                    !.phase = IF ~success THEN "Failed" ELSE @,
                    !.used = IF hit THEN @ \cup {i} ELSE @,
                    !.fallback = IF hit THEN @ ELSE @ \cup {i},
                    !.stale = @ \/ (i \in s.cached /\ ~hit),
                    !.installed = IF success THEN @ \cup {i} ELSE @,
                    !.badUse = @ \/ (hit /\
                        (~s.memo[i].full \/ s.memo[i].key # Key(i) \/ ~good
                         \/ s.binding # 0 \/ (TailInput /\ i = 1))),
                    !.usedWithoutJoin = @ \/ (hit /\ ~s.joined),
                    !.bypassedAdmission = @ \/ (success /\ conflict)]
FinishReconcile == /\ s.phase = "Reconcile" /\ s.todo = {}
                   /\ s' = [s EXCEPT !.phase = "Roots"]
CheckRootsAndSeal == /\ s.phase = "Roots"
                    /\ LET okay == s.runtimeRoots \subseteq s.keep
                                      \/ Fault = "IgnoreRoots"
                       IN s' = [s EXCEPT
                            !.phase = IF okay THEN "Sealed" ELSE "Failed",
                            !.sealed = okay, !.pinned = FALSE, !.cached = {},
                            !.rejectedRoot = ~okay]
Retire == /\ s.phase = "Sealed" \/ (Fault = "EarlyRetire" /\ s.phase = "Roots")
          /\ s' = [s EXCEPT !.phase = "Done", !.retired = Ids \ s.keep,
                  !.recoveredRetirement = s.recovered]

(* Cancelling/joining readers before releasing source protection is atomic in
   Crash. No speculative state is a recovery authority. *)
Crash == /\ ~s.crashed /\ s.phase # "Done"
         /\ s' = [s EXCEPT !.crashed = TRUE, !.phase = "Recovery",
                   !.joined = TRUE, !.pinned = FALSE, !.crashPhase = s.phase,
                   !.cached = IF Fault = "RecoverMemo" THEN @ ELSE {},
                   !.lostAck = s.phase = "Published"]
Recover == /\ s.phase = "Recovery"
           /\ s' = [s EXCEPT !.recovered = TRUE,
                !.phase = IF s.sealed THEN "Sealed"
                          ELSE IF s.selectedE THEN "Marked" ELSE "Trace",
                !.pinned = ~s.sealed, !.cursor = 1, !.part = 0,
                !.installed = {}, !.used = {}, !.fallback = {}]
EarlyUnpin == /\ Fault = "EarlyUnpin" /\ s.phase = "Trace" /\ s.pinned
              /\ s' = [s EXCEPT !.pinned = FALSE]
Retry == /\ Fault = "Retry" /\ s.phase = "Marked" /\ s.attempts = 1
         /\ s' = [s EXCEPT !.attempts = 2]
Unjoined == /\ Fault = "Unjoined" /\ s.phase = "Marked" /\ s.joined
            /\ s' = [s EXCEPT !.joined = FALSE]

Next == Prepare \/ FinishTrace \/ PublishE \/ AckE \/ Commit \/ Relocate
        \/ ChangeRegion \/ ChangeOrigin \/ ChangeAuthority \/ ChangeStore
        \/ ExposeRoot \/ ChangeMapping \/ ChangeSlot \/ ChangeBinding \/ AppendTail \/ CaptureF \/ Reconcile \/ FinishReconcile
        \/ CheckRootsAndSeal \/ Retire \/ Crash \/ Recover
        \/ EarlyUnpin \/ Retry \/ Unjoined
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.cached \subseteq E /\ s.installed \subseteq Ids
          /\ s.used \subseteq E /\ s.fallback \subseteq Ids
          /\ s.frontier \in 0..2 /\ s.retired \subseteq Ids
SourceProtected == s.phase \in {"Trace","Ready","Published","Marked","Reconcile","Roots"}
                   => s.pinned
ExactReceipt == ~s.badUse
JoinBeforeUse == ~s.usedWithoutJoin
FreshF == InF => s.fkeys = Keys /\ s.ffrontier = s.frontier /\ s.keep = Needed
AdmissionPreserved == ~s.bypassedAdmission
RootSafe == s.sealed => s.runtimeRoots \subseteq s.keep
RetirementAuthority == s.retired # {} => s.sealed
NoLiveRetirement == s.retired \cap (s.runtimeRoots \cup Needed) = {}
CacheBound == Outstanding <= Capacity
OnlySealedReads == TailInput => 1 \notin s.prepReads
RetryBound == s.attempts <= 1
WorkBound == s.lastWork <= 1
CrashDropsMemo == s.recovered => s.cached = {}

Witness == CASE Goal = "Fast" -> s.phase = "Done" /\ s.used = E
    [] Goal = "Overlap" -> s.phase = "Done" /\ s.overlap /\ s.used # {}
    [] Goal = "UnrelatedCommit" -> s.phase = "Done" /\ s.frontier > 0 /\ s.used = E
    [] Goal = "ChangedFallback" -> s.phase = "Done" /\ s.stale /\ 1 \in s.fallback /\ 2 \in s.used
    [] Goal = "RelocatedFallback" -> s.phase = "Done" /\ s.moved /\ 2 \in s.fallback
    [] Goal = "AuthorityFallback" -> s.phase = "Done" /\ s.authority = 1 /\ s.used = {}
    [] Goal = "StoreFallback" -> s.phase = "Done" /\ s.store = 2 /\ s.used = {}
    [] Goal = "TailFallback" -> s.phase = "Done" /\ s.tailRevision = 1 /\ 1 \in s.fallback /\ 2 \in s.used
    [] Goal = "BindingFallback" -> s.phase = "Done" /\ s.binding = 1 /\ s.used = {}
    [] Goal = "AdmissionReject" -> s.phase = "Failed" /\ s.admissionConflict /\ 2 \in s.used /\ 2 \notin s.installed
    [] Goal = "MappingFallback" -> s.phase = "Done" /\ s.mappingChanged /\ 2 \in s.fallback
    [] Goal = "Delta" -> s.phase = "Done" /\ 3 \in s.fallback /\ 3 \in s.keep
    [] Goal = "RootReject" -> s.rejectedRoot /\ s.frontier = 0
    [] Goal = "Capacity" -> s.phase = "Done" /\ s.capMiss /\ s.used # {} /\ s.fallback # {}
    [] Goal = "Disabled" -> s.phase = "Done" /\ s.used = {} /\ s.fallback = E
    [] Goal = "SupersededError" -> s.phase = "Done" /\ s.prepError /\ 2 \in s.fallback /\ s.keys[2].version > 0
    [] Goal = "PrepError" -> s.phase = "Failed" /\ s.prepError /\ 2 \in s.fallback
    [] Goal = "LostAck" -> s.phase = "Done" /\ s.lostAck /\ s.recovered /\ s.used = {}
    [] Goal = "CrashBeforeJoin" -> s.phase = "Done" /\ s.recovered /\ s.crashPhase = "Trace" /\ s.used = {}
    [] Goal = "RecoveredRetire" -> s.phase = "Done" /\ s.recoveredRetirement
    [] OTHER -> FALSE
NotWitness == ~Witness
=============================================================================
