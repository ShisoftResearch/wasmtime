--------------------------- MODULE RetirementRepair ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Scenario, Fault
ASSUME Scenario \in {"normal","headactive","headretired","allretired",
  "free","newgen","owner","kind","extent","overlap","range","corrupt","lateconflict"}
ASSUME Fault \in {"none","UnauthorizedRetire","PinnedRetire","LocalPreflight",
  "IgnoreConflict","HeadOnly","SkipRepairFence","EarlyAdmit","EarlyAllocate",
  "BumpRepairGeneration","CleanupBeforeRepair","ReuseOldGeneration","ReusePinnedNeighbor","InventWitness"}
Blocks == 0..4
Main == 0..2
Neighbor == 3..4
LiveStates == {"A","S"}
ExtentStates == {"A","S","R"}
Meta(st,g,o,h,n,k) == [state |-> st, gen |-> g, owner |-> o, head |-> h, len |-> n, kind |-> k]
Initial == [b \in Blocks |-> IF b \in Main
  THEN Meta(IF b = 1 THEN "S" ELSE "A",0,7,0,3,"data")
  ELSE Meta("A",0,9,3,2,"data")]
GoodPartial == [Initial EXCEPT ![0].state = "R"]
Image == CASE Scenario = "headactive" -> [Initial EXCEPT ![1].state = "R", ![2].state = "R"]
  [] Scenario = "headretired" -> GoodPartial
  [] Scenario = "allretired" -> [b \in Blocks |-> IF b \in Main THEN [Initial[b] EXCEPT !.state = "R"] ELSE Initial[b]]
  [] Scenario = "free" -> [GoodPartial EXCEPT ![2] = Meta("F",0,0,5,0,"free")]
  [] Scenario = "newgen" -> [GoodPartial EXCEPT ![2].gen = 1]
  [] Scenario = "owner" -> [GoodPartial EXCEPT ![2].owner = 8]
  [] Scenario = "kind" -> [GoodPartial EXCEPT ![2].kind = "undo"]
  [] Scenario = "extent" -> [GoodPartial EXCEPT ![2].len = 2]
  [] Scenario = "overlap" -> [GoodPartial EXCEPT ![3] = Meta("R",0,9,2,2,"data")]
  [] Scenario = "range" -> [GoodPartial EXCEPT ![0].len = 6]
  [] Scenario = "corrupt" -> [GoodPartial EXCEPT ![2].state = "bad"]
  [] Scenario = "lateconflict" -> [GoodPartial EXCEPT ![3].state = "R", ![4].owner = 8]
  [] OTHER -> Initial
BadFixture == Scenario \in {"free","newgen","owner","kind","extent","overlap","range","corrupt","lateconflict"}
Identity(m) == <<m.gen,m.owner,m.head,m.len,m.kind>>
Span(m) == {b \in Blocks : b >= m.head /\ b < m.head + m.len}
Shape(m,b) == /\ m.state \in ExtentStates /\ m.kind \in {"data","undo","log"}
  /\ m.len > 0 /\ m.head + m.len <= 5 /\ b \in Span(m)
  /\ (m.kind = "log" => m.len = 1)
ExtentValid(d,b) == /\ Shape(d[b],b)
  /\ \A j \in Span(d[b]) : d[j].state \in ExtentStates /\ Identity(d[j]) = Identity(d[b])
ValidImage(d) == \A b \in Blocks : ExtentValid(d,b)
RetiredPlan(d) == UNION {Span(d[b]) : b \in {r \in Blocks : d[r].state = "R"}}
AllRetired(d) == \A b \in Main : d[b].state = "R"
AllActive(d) == \A b \in Main : d[b].state \in LiveStates
NextGeneration(g) == IF Fault = "ReuseOldGeneration" THEN g ELSE g+1
VARIABLE s
vars == <<s>>
Init == s = [ram |-> Image, disk |-> Image, phase |-> "validate", pc |-> 0,
  gen |-> 0, authority |-> IF Scenario = "normal" THEN {} ELSE {0},
  pinned |-> Scenario = "normal", crashes |-> 0, preflightOK |-> FALSE,
  preflightImage |-> Image, plan |-> {}, repairWrites |-> 0, repairFenced |-> FALSE,
  rebuilt |-> FALSE, orphanDone |-> FALSE, admitted |-> FALSE,
  error |-> FALSE, done |-> FALSE, retiredSafe |-> {}, high |-> [b \in Blocks |-> Image[b].gen],
  repairPasses |-> 0, wroteWithoutAuthority |-> FALSE, wrotePinned |-> FALSE,
  cleanedEarly |-> FALSE, interruptedRepair |-> FALSE]

ValidateAll == /\ s.phase = "validate"
  /\ LET valid == IF Fault = "LocalPreflight" THEN ExtentValid(s.disk,0)
       ELSE IF Fault = "IgnoreConflict" THEN TRUE ELSE ValidImage(s.disk)
     IN s' = [s EXCEPT !.preflightImage = s.disk, !.preflightOK = valid,
       !.plan = IF Fault = "InventWitness" THEN Main
           ELSE IF Fault = "LocalPreflight" THEN RetiredPlan(s.disk) \cap Main ELSE RetiredPlan(s.disk),
       !.gen = IF valid THEN s.disk[0].gen ELSE @,
       !.phase = IF valid THEN "repair" ELSE "done", !.pc = 0,
       !.error = ~valid, !.done = ~valid]
RepairOne == /\ s.phase = "repair" /\ s.pc \in Blocks
  /\ LET b == s.pc
         change == b \in s.plan /\ (s.ram[b].state \in LiveStates \/ Fault = "BumpRepairGeneration")
           /\ (Fault # "HeadOnly" \/ b = 0)
         after == [s.ram[b] EXCEPT !.state = "R",
           !.gen = IF Fault = "BumpRepairGeneration" THEN @+1 ELSE @]
     IN s' = [s EXCEPT !.ram[b] = IF change THEN after ELSE @,
       !.repairWrites = IF change THEN @+1 ELSE @, !.pc = @+1]
RepairEnd == /\ s.phase = "repair" /\ s.pc = 5
  /\ s' = [s EXCEPT !.phase = "repairFence"]
FenceRepair == /\ s.phase = "repairFence"
  /\ (s.ram = s.disk \/ Fault = "SkipRepairFence")
  /\ s' = [s EXCEPT !.repairFenced = Fault # "SkipRepairFence",
       !.retiredSafe = IF AllRetired(s.disk) /\ s.ram = s.disk THEN @ \cup {s.gen} ELSE @,
       !.repairPasses = @+1, !.phase = "rebuild"]
Rebuild == /\ s.phase = "rebuild"
  /\ s' = [s EXCEPT !.rebuilt = TRUE, !.phase = "orphan"]
Orphans == /\ s.phase = "orphan"
  /\ s' = [s EXCEPT !.orphanDone = TRUE, !.phase = "admit"]
Admit == /\ (s.phase = "admit" \/ (Fault = "EarlyAdmit" /\ s.phase = "repair"))
  /\ s' = [s EXCEPT !.admitted = TRUE, !.phase = "ready"]
Finish == /\ s.phase = "ready" /\ s.gen = 2
  /\ s' = [s EXCEPT !.done = TRUE, !.phase = "done"]
BeginRetire == /\ s.phase = "ready" /\ s.gen < 2 /\ AllActive(s.ram)
  /\ s' = [s EXCEPT !.phase = "authorize", !.admitted = FALSE,
       !.preflightOK = FALSE, !.repairFenced = FALSE, !.rebuilt = FALSE, !.orphanDone = FALSE,
       !.repairWrites = 0]
Authorize == /\ s.phase = "authorize"
  /\ s' = [s EXCEPT !.authority = IF Fault = "UnauthorizedRetire" THEN @ ELSE @ \cup {s.gen},
       !.phase = "unpin"]
Unpin == /\ s.phase = "unpin"
  /\ s' = [s EXCEPT !.pinned = Fault = "PinnedRetire", !.phase = "retire", !.pc = 0]
RetireOne == /\ s.phase = "retire" /\ s.pc \in Main
  /\ LET b == s.pc
     IN s' = [s EXCEPT !.ram[b].state = "R", !.pc = @+1,
       !.wroteWithoutAuthority = @ \/ s.gen \notin s.authority,
       !.wrotePinned = @ \/ s.pinned]
RetireEnd == /\ s.phase = "retire" /\ s.pc = 3
  /\ s' = [s EXCEPT !.phase = "retireFence"]
FenceRetire == /\ s.phase = "retireFence" /\ s.ram = s.disk
  /\ s' = [s EXCEPT !.retiredSafe = @ \cup {s.gen}, !.phase = "validate",
       !.repairWrites = 0, !.preflightOK = FALSE]
Allocate ==
  /\ ((s.phase = "ready" /\ AllRetired(s.disk) /\ s.gen < 2)
       \/ (Fault = "EarlyAllocate" /\ s.phase = "repair" /\ s.gen < 2))
  /\ LET targets == IF Fault = "ReusePinnedNeighbor" THEN Blocks ELSE Main
     IN s' = [s EXCEPT !.ram = [b \in Blocks |-> IF b \in targets
          THEN [s.ram[b] EXCEPT !.state = "A", !.gen = NextGeneration(s.gen)] ELSE s.ram[b]],
       !.phase = "allocationFence"]
FenceAllocate == /\ s.phase = "allocationFence" /\ s.ram = s.disk
  /\ s' = [s EXCEPT !.gen = s.ram[0].gen, !.pinned = TRUE, !.phase = "validate",
       !.preflightOK = FALSE, !.repairFenced = FALSE, !.rebuilt = FALSE,
       !.orphanDone = FALSE, !.admitted = FALSE, !.repairWrites = 0]
PersistOne ==
  /\ ~s.done
  /\ \E b \in Blocks :
      /\ s.ram[b] # s.disk[b]
      /\ s' = [s EXCEPT !.disk[b] = s.ram[b],
           !.high[b] = IF s.ram[b].gen > @ THEN s.ram[b].gen ELSE @]
CleanupEarly ==
  /\ Fault = "CleanupBeforeRepair" /\ s.phase = "validate"
  /\ \E b \in Main :
      /\ s.disk[b].state \in LiveStates /\ "R" \in {s.disk[j].state : j \in Main}
      /\ s' = [s EXCEPT !.ram[b] = Meta("F",0,0,5,0,"free"), !.cleanedEarly = TRUE]
Crash == /\ s.crashes < 2 /\ ~s.done
  /\ s' = [s EXCEPT !.ram = s.disk, !.phase = "validate", !.pc = 0,
       !.crashes = @+1, !.preflightOK = FALSE, !.preflightImage = s.disk,
       !.plan = {}, !.repairWrites = 0, !.repairFenced = FALSE, !.rebuilt = FALSE,
       !.orphanDone = FALSE, !.admitted = FALSE,
       !.pinned = s.disk[0].gen \notin s.authority,
       !.interruptedRepair = @ \/ (s.phase \in {"repair","repairFence"} /\ s.repairWrites > 0 /\ s.ram # s.disk)]
Step == ValidateAll \/ RepairOne \/ RepairEnd \/ FenceRepair \/ Rebuild \/ Orphans \/ Admit
  \/ Finish \/ BeginRetire \/ Authorize \/ Unpin \/ RetireOne \/ RetireEnd \/ FenceRetire
  \/ Allocate \/ FenceAllocate \/ PersistOne \/ CleanupEarly
Spec == Init /\ [][Step \/ Crash]_vars
FairSpec == Spec /\ WF_vars(Step)
EventuallyComplete == <>s.done

TypeOK == /\ s.crashes \in 0..2 /\ s.gen \in 0..2 /\ s.pc \in 0..5
  /\ s.authority \subseteq 0..1 /\ s.retiredSafe \subseteq 0..1
  /\ DOMAIN s.disk = Blocks /\ DOMAIN s.ram = Blocks /\ s.plan \subseteq Blocks
  /\ s.repairPasses \in 0..7
  /\ \A b \in Blocks : s.disk[b].gen \in 0..2 /\ s.ram[b].gen \in 0..2
WriterRetirementAuthorized == ~s.wroteWithoutAuthority
WriterPinsDischarged == ~s.wrotePinned
GlobalPreflightBeforeMutation == s.repairWrites > 0 => s.preflightOK /\ ValidImage(s.preflightImage)
RepairHasRetiredWitness == s.repairWrites > 0 => \E b \in Blocks : s.preflightImage[b].state = "R"
RepairIdentityPreserved == s.phase \in {"repair","repairFence"} =>
  \A b \in Blocks : Identity(s.ram[b]) = Identity(s.preflightImage[b])
RepairFenceBeforeRebuild == s.rebuilt /\ s.phase \in {"orphan","admit","ready"} => s.repairFenced /\ s.ram = s.disk
RepairUniformBeforeRebuild == s.rebuilt /\ s.phase \in {"orphan","admit","ready"} =>
  \A b \in s.plan : s.disk[b].state = "R"
AdmissionAfterRepair == s.admitted => s.preflightOK /\ s.repairFenced /\ s.rebuilt /\ s.orphanDone
AllocationAfterRepair == s.phase = "allocationFence" => s.preflightOK /\ s.repairFenced /\ s.rebuilt /\ s.orphanDone
NoGenerationRegression == \A b \in Blocks : s.disk[b].gen >= s.high[b]
NoRetiredGenerationReactivated == \A b \in Main : s.disk[b].state \in LiveStates => s.disk[b].gen \notin s.retiredSafe
PinnedNeighborUnchanged == \A b \in Neighbor : s.ram[b] = Image[b] /\ s.disk[b] = Image[b]
OrphansAfterRepair == ~s.cleanedEarly
CorruptFixtureRejected == BadFixture /\ s.done => s.error /\ ~s.admitted
BadFixtureNotMutated == BadFixture => s.ram = Image /\ s.disk = Image
ErrorNeverAdmits == s.error => ~s.admitted
ErrorRequiresConflictingImage == s.error => ~ValidImage(s.disk)
SuccessfulEndExact == s.done /\ ~s.error => s.gen = 2 /\ s.admitted /\ AllActive(s.disk)
NoHeadActiveWitness == ~(s.phase = "validate" /\ s.crashes > 0 /\ s.disk[0].state = "A" /\ s.disk[2].state = "R")
NoHeadRetiredWitness == ~(s.phase = "validate" /\ s.crashes > 0 /\ s.disk[0].state = "R" /\ s.disk[2].state \in LiveStates)
NoRepeatedRepairCrashWitness == ~(s.phase = "validate" /\ s.crashes = 2 /\ s.repairPasses > 0 /\ "R" \in {s.disk[b].state : b \in Main})
NoMidRepairCrashWitness == ~(s.crashes = 2 /\ s.interruptedRepair /\ s.done /\ ~s.error /\ s.gen = 2)
NoTwoReuseCyclesWitness == ~(s.done /\ ~s.error /\ s.gen = 2 /\ s.crashes = 2 /\ s.retiredSafe = {0,1})
NoFailClosedAllocationWitness == ~(s.done /\ s.error /\ Scenario = "normal" /\ Cardinality({s.disk[b].gen : b \in Main}) > 1)
NoAlreadyRetiredIdempotenceWitness == ~(Scenario = "allretired" /\ s.phase = "ready" /\ s.gen = 0 /\ s.repairWrites = 0 /\ s.repairPasses > 1)
=============================================================================
