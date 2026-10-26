------------------------------ MODULE StreamBirth ------------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Scenario, Fault, Generation
ASSUME Generation \in {0,1}
ASSUME Scenario \in {"fresh","unused_lease","cross_region","observed_high",
 "known_closed","known_anchor","provisional","object_only","undo_only",
 "below_floor","missing_zero","middle_gap","known_reset","anchor_reused",
 "maintenance","unknown_scope","exhaustion","missing_newest"}
ASSUME Fault \in {"none","DropIssuedHighwater","KeepUnusedLease","KeepCrossRegion",
 "UseScopedFloor","AllowBelowFloor","AllowMissingZero","AllowMiddleGap",
 "KnownAsGenesis","IgnoreAnchor","AllowMaintenance","AllowUnknownScope",
 "EarlyTrim","OmitPrevious","OmitBirth","RestoreScoped","IgnoreObserved",
 "SkipRollback","ApplyProvisional","WrapName","ChooseOldSeal"}
Regions == {0,1}
MaxName == 7
Known == <<0,1>>
Maximum(xs) == IF xs = {} THEN 0 ELSE CHOOSE x \in xs : \A y \in xs : x >= y
Names(keys) == {k[2] : k \in keys}
Continuous(q) == q = {} \/ q = 0..Maximum(q)
Closed(mode,cut,block,gen) == [mode |-> mode, cut |-> cut, nextLog |-> cut+1, block |-> block, gen |-> gen]
Genesis(block,gen,logs) == [mode |-> IF logs = {} THEN "none" ELSE "anchor",
 cut |-> 0, nextLog |-> IF logs = {} THEN 0 ELSE Maximum(logs)+1, block |-> block, gen |-> gen]
InitialDescriptor == IF Scenario \in {"known_anchor","anchor_reused"}
 THEN Genesis(11,0,{0}) ELSE Closed("empty",2,11,0)
InitialContract == [k \in {Known} |-> InitialDescriptor]
InitialFloors == IF Fault = "DropIssuedHighwater" THEN [r \in Regions |-> 2]
 ELSE [r \in Regions |-> IF Scenario = "exhaustion" THEN 7+r ELSE 3+r]
InitialIssued == IF Scenario = "exhaustion" THEN {1,2,3,7} ELSE {1,2,3}
InitialHighwater == Maximum({InitialFloors[r] : r \in Regions})
Physical(logs,block,gen,status,data,undo,role) == [logs |-> logs, block |-> block,
 gen |-> gen, status |-> status, data |-> data, undo |-> undo, restored |-> FALSE, role |-> role]
InitialPhysical == IF InitialDescriptor.mode = "anchor"
 THEN [k \in {Known} |-> Physical({0},11,0,"committed",TRUE,FALSE,"application")]
 ELSE [k \in {} |-> 0]
Direct == Scenario \in {"below_floor","missing_zero","middle_gap","known_reset",
 "anchor_reused","maintenance","unknown_scope"}
KnownRequest == Scenario \in {"known_closed","known_anchor","known_reset","anchor_reused"}
RequestedOldName == IF Scenario = "cross_region" THEN 1 ELSE 2
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "writer", pc |-> 0, heads |-> {}, crashed |-> FALSE,
 contracts |-> [e \in 1..2 |-> InitialContract], floors |-> [e \in 1..2 |-> InitialFloors],
 issuedAtSeal |-> [e \in 1..2 |-> {}], observedAtSeal |-> [e \in 1..2 |-> {}],
 physical |-> InitialPhysical, nextName |-> IF Scenario = "observed_high" THEN 6 ELSE InitialHighwater,
 bound |-> <<1,0>>, births |-> {}, oldLeaseRebound |-> FALSE, durableIssued |-> InitialIssued,
 committed |-> IF InitialDescriptor.mode = "anchor" THEN {Known} ELSE {},
 trimmed |-> {}, trimmedWithoutCut |-> {}, selected |-> 0, valid |-> FALSE,
 admitted |-> FALSE, applied |-> {}, replayed |-> [k \in {} |-> {}],
 done |-> FALSE, error |-> FALSE,
 restoredNext |-> 0, observedBeforeProbe |-> {}, probeName |-> 0,
 exhausted |-> FALSE, wrapped |-> FALSE, newestBody |-> TRUE]
BirthFloor(e) == Maximum({s.floors[e][r] : r \in Regions})
ExpectedRestore == Maximum({BirthFloor(s.selected),Maximum(Names(DOMAIN s.physical))+1})
SealInitial == /\ s.phase = "writer" /\ s.pc = 0
 /\ s' = [s EXCEPT !.heads = {1}, !.issuedAtSeal[1] = InitialIssued,
      !.observedAtSeal[1] = DOMAIN s.physical, !.pc = 1]
ChosenName == IF KnownRequest THEN 1
 ELSE IF Scenario = "below_floor" THEN 2
 ELSE IF Fault = "KeepUnusedLease" /\ Scenario = "unused_lease" THEN 2
 ELSE IF Fault = "KeepCrossRegion" /\ Scenario = "cross_region" THEN 1
 ELSE IF Fault = "UseScopedFloor" THEN s.floors[1][0]
 ELSE IF Fault = "WrapName" /\ s.nextName > MaxName THEN 1 ELSE s.nextName
ChosenKey == <<IF KnownRequest THEN 0 ELSE IF Scenario = "unknown_scope" THEN 2 ELSE 1,ChosenName>>
ChosenLogs == CASE Scenario = "known_closed" -> {3}
 [] Scenario \in {"known_anchor","anchor_reused"} -> {0}
 [] Scenario = "known_reset" -> {0}
 [] Scenario = "missing_zero" -> {1}
 [] Scenario = "middle_gap" -> {0,2}
 [] Scenario \in {"object_only","undo_only"} -> {}
 [] OTHER -> {0}
BindAndConstruct == /\ s.phase = "writer" /\ s.pc = 1
 /\ IF s.nextName > MaxName /\ Fault # "WrapName" THEN
      s' = [s EXCEPT !.exhausted = TRUE, !.phase = "discover"]
    ELSE LET key == ChosenKey
             old == s.physical
             record == Physical(ChosenLogs,
                IF KnownRequest THEN 11 ELSE 100+ChosenName,
                IF Scenario = "anchor_reused" THEN 1 ELSE IF KnownRequest THEN 0 ELSE Generation,
                IF Scenario \in {"object_only","undo_only"} THEN "none" ELSE "pending",
                Scenario # "undo_only",Scenario \in {"provisional","undo_only"},
                IF Scenario = "maintenance" THEN "maintenance" ELSE "application")
         IN s' = [s EXCEPT !.physical = [k \in DOMAIN old \cup {key} |-> IF k = key THEN record ELSE old[k]],
              !.bound = key, !.births = IF KnownRequest THEN @ ELSE {key},
              !.oldLeaseRebound = ~KnownRequest /\ ChosenName >= BirthFloor(1),
              !.durableIssued = @ \cup {ChosenName},
              !.nextName = IF KnownRequest THEN @ ELSE ChosenName+1,
              !.wrapped = Fault = "WrapName" /\ s.nextName > MaxName, !.pc = 2]
FinishPublication == /\ s.phase = "writer" /\ s.pc = 2
 /\ LET pending == s.physical[s.bound].status = "pending"
        commit == pending /\ Scenario # "provisional"
    IN s' = [s EXCEPT !.physical[s.bound].status = IF commit THEN "committed"
          ELSE IF pending THEN "rolledback" ELSE @,
         !.physical[s.bound].restored = pending /\ Scenario = "provisional",
         !.committed = IF commit THEN @ \cup {s.bound} ELSE @,
         !.phase = IF Direct THEN "discover" ELSE @, !.pc = 3]
EarlyTrim == /\ s.phase = "writer" /\ s.pc = 3 /\ Fault = "EarlyTrim"
 /\ s' = [s EXCEPT !.physical = [k \in DOMAIN @ \ {s.bound} |-> s.physical[k]],
      !.trimmed = @ \cup {s.bound}, !.trimmedWithoutCut = @ \cup {s.bound}, !.pc = 4]
NextKeys == DOMAIN s.contracts[1] \cup DOMAIN s.physical
NextDescriptor(k) == IF k \notin DOMAIN s.physical THEN s.contracts[1][k]
 ELSE LET p == s.physical[k] IN
   IF p.status = "committed" THEN Closed("empty",Maximum(p.logs),p.block,p.gen)
   ELSE IF k \in DOMAIN s.contracts[1] THEN s.contracts[1][k]
   ELSE Genesis(p.block,p.gen,p.logs)
PublishReplacement == /\ s.phase = "writer" /\ s.pc = 3 /\ Fault # "EarlyTrim"
 /\ LET keys == IF Fault = "OmitPrevious" THEN NextKeys \ {Known}
              ELSE IF Fault = "OmitBirth" THEN NextKeys \ s.births ELSE NextKeys
        floor == Maximum({s.nextName,BirthFloor(1)})
    IN s' = [s EXCEPT !.contracts[2] = [k \in keys |-> NextDescriptor(k)],
      !.floors[2] = [r \in Regions |-> floor],
      !.issuedAtSeal[2] = s.durableIssued, !.observedAtSeal[2] = DOMAIN s.physical,
      !.heads = @ \cup {2}, !.newestBody = Scenario # "missing_newest", !.pc = 4]
RetireCovered == /\ s.phase = "writer" /\ s.pc = 4
 /\ LET removed == {k \in s.births : 2 \in s.heads /\ k \in DOMAIN s.contracts[2]
                        /\ s.contracts[2][k].mode = "empty"}
    IN s' = [s EXCEPT !.physical = [k \in DOMAIN @ \ removed |-> s.physical[k]],
      !.trimmed = @ \cup removed, !.pc = 5]
RemoveOldHead == /\ s.phase = "writer" /\ s.pc = 5
 /\ s' = [s EXCEPT !.heads = IF 2 \in @ THEN {2} ELSE @, !.phase = "discover"]
Crash == /\ s.phase = "writer" /\ s.pc > 0 /\ ~s.crashed
 /\ s' = [s EXCEPT !.crashed = TRUE, !.phase = "discover", !.nextName = 0]
Discover == /\ s.phase = "discover"
 /\ s' = [s EXCEPT !.selected = IF Fault = "ChooseOldSeal" /\ 1 \in s.heads THEN 1 ELSE Maximum(s.heads),
      !.phase = "validate"]
KnownOK(k,e) == LET d == s.contracts[e][k]
                   p == s.physical[k]
               IN CASE d.mode = "empty" ->
                  LET tail == {q \in p.logs : q > d.cut} IN
                  /\ (p.logs = {} \/ tail # {} \/ Maximum(p.logs) <= d.cut)
                  /\ (tail = {} \/ tail = d.nextLog..Maximum(tail))
                  /\ (d.cut \in p.logs => p.block = d.block /\ p.gen = d.gen)
                [] d.mode = "anchor" -> Continuous(p.logs) /\ 0 \in p.logs
                    /\ p.block = d.block /\ p.gen = d.gen
                [] OTHER -> Continuous(p.logs)
UnknownOK(k,e) == /\ k[1] \in Regions /\ k[2] >= BirthFloor(e) /\ k[2] <= MaxName
 /\ s.physical[k].role = "application" /\ Continuous(s.physical[k].logs)
ReplaySet(k,e) == IF k \in DOMAIN s.contracts[e] /\ s.contracts[e][k].mode = "empty"
 THEN {q \in s.physical[k].logs : q > s.contracts[e][k].cut} ELSE s.physical[k].logs
ReaderKeyOK(k,e) == IF k \in DOMAIN s.contracts[e] THEN KnownOK(k,e) ELSE UnknownOK(k,e)
ReaderAccepts(k,e) == IF Fault = "KnownAsGenesis" /\ k \in DOMAIN s.contracts[e]
 THEN Continuous(s.physical[k].logs)
 ELSE IF Fault = "IgnoreAnchor" /\ k = Known THEN Continuous(s.physical[k].logs)
 ELSE IF Fault = "AllowBelowFloor" /\ k \notin DOMAIN s.contracts[e]
 THEN k[1] \in Regions /\ Continuous(s.physical[k].logs)
 ELSE IF Fault = "AllowMissingZero" /\ k \notin DOMAIN s.contracts[e]
 THEN k[1] \in Regions /\ k[2] >= BirthFloor(e)
 ELSE IF Fault = "AllowMiddleGap" /\ k \notin DOMAIN s.contracts[e]
 THEN k[1] \in Regions /\ k[2] >= BirthFloor(e) /\ 0 \in s.physical[k].logs
 ELSE IF Fault = "AllowMaintenance" /\ k \notin DOMAIN s.contracts[e]
 THEN k[1] \in Regions /\ k[2] >= BirthFloor(e) /\ Continuous(s.physical[k].logs)
 ELSE IF Fault = "AllowUnknownScope" /\ k \notin DOMAIN s.contracts[e]
 THEN k[2] >= BirthFloor(e) /\ Continuous(s.physical[k].logs)
 ELSE ReaderKeyOK(k,e)
Validate == /\ s.phase = "validate"
 /\ LET valid == (s.selected # 2 \/ s.newestBody)
          /\ \A k \in DOMAIN s.physical : ReaderAccepts(k,s.selected)
    IN s' = [s EXCEPT !.valid = valid, !.error = ~valid,
       !.replayed = [k \in DOMAIN s.physical |-> IF Fault = "KnownAsGenesis"
          THEN s.physical[k].logs ELSE ReplaySet(k,s.selected)],
       !.phase = IF valid THEN "rollback" ELSE "done", !.done = ~valid]
Rollback == /\ s.phase = "rollback"
 /\ s' = [s EXCEPT !.physical = IF Fault = "SkipRollback" THEN @
       ELSE [k \in DOMAIN @ |-> IF s.physical[k].status = "pending"
          THEN [s.physical[k] EXCEPT !.status = "rolledback", !.restored = TRUE] ELSE s.physical[k]],
      !.phase = "restore"]
Restore == /\ s.phase = "restore"
 /\ s' = [s EXCEPT !.restoredNext = IF Fault = "RestoreScoped" THEN s.floors[s.selected][0]
       ELSE IF Fault = "IgnoreObserved" THEN BirthFloor(s.selected) ELSE ExpectedRestore,
      !.observedBeforeProbe = DOMAIN s.physical, !.phase = "admit"]
Admit == /\ s.phase = "admit"
 /\ s' = [s EXCEPT !.admitted = TRUE,
      !.applied = {k \in DOMAIN s.physical : s.physical[k].status = "committed" /\ s.replayed[k] # {}}
         \cup (IF Fault = "ApplyProvisional" THEN {k \in DOMAIN s.physical : s.physical[k].status = "rolledback"} ELSE {}),
      !.phase = "probe"]
Probe == /\ s.phase = "probe"
 /\ s' = [s EXCEPT !.probeName = IF s.restoredNext > MaxName THEN 0 ELSE s.restoredNext,
      !.exhausted = s.exhausted \/ s.restoredNext > MaxName,
      !.phase = "done", !.done = TRUE]
Advance == SealInitial \/ BindAndConstruct \/ FinishPublication \/ EarlyTrim \/ PublishReplacement
 \/ RetireCovered \/ RemoveOldHead \/ Discover \/ Validate \/ Rollback \/ Restore \/ Admit \/ Probe
Next == Advance \/ Crash
Spec == Init /\ [][Next]_vars /\ WF_vars(Advance)
EventuallyDone == <>s.done

TypeOK == /\ s.phase \in {"writer","discover","validate","rollback","restore","admit","probe","done"}
 /\ s.pc \in 0..5 /\ s.heads \subseteq {1,2} /\ s.nextName \in 0..8
 /\ s.restoredNext \in 0..8 /\ s.probeName \in 0..MaxName
 /\ \A k \in DOMAIN s.physical : /\ k[1] \in 0..2 /\ k[2] \in 1..MaxName
      /\ s.physical[k].gen \in {0,1} /\ s.physical[k].logs \subseteq 0..3
      /\ s.physical[k].status \in {"none","pending","committed","rolledback"}
HighwaterCoversIssuedNames == \A e \in s.heads :
 \A n \in s.issuedAtSeal[e] : n < BirthFloor(e)
FreshNamesAboveCapturedHighwater == ~Direct =>
 \A k \in s.births : k[2] >= BirthFloor(1) /\ k[2] \notin InitialIssued
UnusedLeaseRebound == Scenario = "unused_lease" /\ s.births # {} => s.oldLeaseRebound
CrossRegionOldNameRebound == Scenario = "cross_region" /\ s.births # {} => s.bound[2] # 1
NoUncapturedPrefixTrim == s.trimmedWithoutCut = {}
CumulativeInventory == 2 \in s.heads =>
 DOMAIN s.contracts[2] = DOMAIN s.contracts[1] \cup s.observedAtSeal[2]
LatestSealBeforeBody == s.selected > 0 => s.selected = Maximum(s.heads)
ReaderBirthEligibility == s.admitted =>
 \A k \in s.observedBeforeProbe : k \notin DOMAIN s.contracts[s.selected] => UnknownOK(k,s.selected)
ReaderKnownDescriptorExact == s.admitted =>
 \A k \in s.observedBeforeProbe : k \in DOMAIN s.contracts[s.selected] => KnownOK(k,s.selected) /\ s.replayed[k] = ReplaySet(k,s.selected)
RestoredAllocatorExact == s.phase \in {"admit","probe","done"} /\ s.valid => s.restoredNext = ExpectedRestore
NoUnresolvedAdmission == s.admitted => \A k \in DOMAIN s.physical : s.physical[k].status # "pending"
NoUncommittedEffects == s.applied \subseteq s.committed
NoDurableNameReuse == s.probeName # 0 =>
 s.probeName >= BirthFloor(s.selected) /\ s.probeName \notin Names(s.observedBeforeProbe)
CheckedNameExhaustion == ~s.wrapped /\ (s.restoredNext > MaxName => s.probeName = 0)
WriterSafety == HighwaterCoversIssuedNames /\ FreshNamesAboveCapturedHighwater
 /\ UnusedLeaseRebound /\ CrossRegionOldNameRebound /\ NoUncapturedPrefixTrim /\ CumulativeInventory
ReaderSafety == LatestSealBeforeBody /\ ReaderBirthEligibility /\ ReaderKnownDescriptorExact
 /\ RestoredAllocatorExact /\ NoUnresolvedAdmission /\ NoUncommittedEffects
 /\ NoDurableNameReuse /\ CheckedNameExhaustion
Safe == WriterSafety /\ ReaderSafety
NoUnusedLeaseRebindingWitness == ~(s.done /\ s.admitted /\ Scenario = "unused_lease" /\ s.bound = <<1,4>>)
NoCrossRegionWitness == ~(s.done /\ s.admitted /\ Scenario = "cross_region" /\ s.bound = <<1,4>>)
NoGenerationOneBirthWitness == ~(s.done /\ s.admitted /\ s.crashed /\ s.selected = 1 /\ Generation = 1
 /\ s.bound \in DOMAIN s.physical /\ s.physical[s.bound].gen = 1)
NoProvisionalRollbackWitness == ~(s.done /\ s.admitted /\ s.crashed /\ s.selected = 1
 /\ Scenario = "provisional" /\ s.bound \in DOMAIN s.physical /\ s.physical[s.bound].status = "rolledback" /\ s.applied = {})
NoRepeatedSealRetainedBirthWitness == ~(s.done /\ s.admitted /\ s.heads = {2}
 /\ s.births # {} /\ s.bound \notin DOMAIN s.physical /\ s.bound \in DOMAIN s.contracts[2])
NoObservedMaximumRestoreWitness == ~(s.done /\ s.admitted /\ s.crashed /\ s.selected = 1
 /\ Scenario = "observed_high" /\ s.restoredNext = 7 /\ s.probeName = 7)
=============================================================================
