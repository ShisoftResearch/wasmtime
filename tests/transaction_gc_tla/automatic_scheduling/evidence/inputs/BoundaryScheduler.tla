---------------------- MODULE BoundaryScheduler ----------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, Calls, Period, CrashBudget, ErrorBudget, InitiallyPinned
ASSUME /\ Fault \in {"none", "early-root", "nested", "retro-error", "forget-intent", "no-gate"}
       /\ Calls \in 1..4 /\ Period \in 1..Calls
       /\ CrashBudget \in 0..1 /\ ErrorBudget \in 0..1
       /\ InitiallyPinned \in BOOLEAN
VARIABLE s
vars == <<s>>
Phases == {"idle", "capture", "mark", "F", "cleanup"}
Closed == s.phase \in {"capture", "F", "cleanup"}
Need == s.phase # "idle" \/ s.due
PreBlocked == Closed \/ s.latch \/ (s.phase = "idle" /\ s.due)
MaintenanceHost == s.host \in {"boundary", "rooted"}
  \/ (Fault = "early-root" /\ s.host = "unrooted")
  \/ (Fault = "nested" /\ s.host = "guest")
PreRequired == s.host # "boundary" \/ PreBlocked \/ s.next > Calls

Init == s = [phase |-> "idle", durable |-> "idle", cursor |-> 0,
  savedCursor |-> 0, next |-> 1, host |-> "boundary", output |-> 0,
  committed |-> {}, success |-> {}, failed |-> {}, refused |-> {}, roots |-> {},
  tick |-> 0, due |-> FALSE, budget |-> 1, latch |-> FALSE,
  crashes |-> CrashBudget, errors |-> ErrorBudget, pinned |-> InitiallyPinned,
  attempts |-> 0, steps |-> 0, cycles |-> 0, postSteps |-> 0,
  unsafeRoot |-> FALSE, nested |-> FALSE, status |-> "ready",
  witness |-> 0, event |-> "Init"]

Begin ==
  /\ s.host = "boundary" /\ s.next <= Calls
  /\ (~PreBlocked \/ Fault = "no-gate")
  /\ s' = [s EXCEPT !.host = "guest", !.output = s.next,
       !.next = @ + 1, !.postSteps = 0, !.event = "Begin"]
Commit ==
  /\ s.host = "guest"
  /\ s' = [s EXCEPT !.host = "unrooted", !.budget = 1,
       !.committed = @ \cup {s.output}, !.tick = IF @ < Period THEN @ + 1 ELSE @,
       !.due = @ \/ s.tick + 1 >= Period, !.event = "Commit"]
RootReturn ==
  /\ s.host = "unrooted"
  /\ s' = [s EXCEPT !.host = "rooted", !.roots = @ \cup {s.output},
       !.event = "RootReturn"]
Deliver ==
  /\ s.host = "rooted" /\ (~Need \/ s.budget = 0)
  /\ s' = [s EXCEPT !.host = "boundary", !.budget = 1,
       !.success = IF Fault = "retro-error" /\ s.status = "retry" THEN @ ELSE @ \cup {s.output},
       !.failed = IF Fault = "retro-error" /\ s.status = "retry" THEN @ \cup {s.output} ELSE @,
       !.event = "Deliver"]
Refuse ==
  /\ s.host = "boundary" /\ s.next <= Calls /\ PreBlocked /\ s.budget = 0
  /\ s' = [s EXCEPT !.refused = @ \cup {s.next}, !.next = @ + 1,
       !.budget = 1, !.event = "RefuseBeforeGuest"]
Poll ==
  /\ s.host = "boundary" /\ s.next > Calls /\ Need /\ s.budget = 0
  /\ s' = [s EXCEPT !.budget = 1, !.event = "HostPoll"]

AttemptAllowed == MaintenanceHost /\ Need /\ PreRequired /\ s.budget = 1
Step ==
  /\ AttemptAllowed /\ ~(s.phase = "cleanup" /\ s.pinned)
  /\ LET nextPhase == CASE s.phase = "idle" -> "capture"
                    [] s.phase = "capture" -> "mark"
                    [] s.phase = "mark" -> IF s.cursor = 1 THEN "F" ELSE "mark"
                    [] s.phase = "F" -> "cleanup"
                    [] OTHER -> "idle"
         nextCursor == IF s.phase = "mark" THEN s.cursor + 1
                       ELSE IF s.phase = "capture" THEN 0 ELSE s.cursor
     IN s' = [s EXCEPT !.phase = nextPhase,
       !.durable = IF s.phase = "idle" THEN @ ELSE nextPhase,
       !.cursor = nextCursor,
       !.savedCursor = IF s.phase = "idle" THEN @ ELSE nextCursor,
       !.budget = 0, !.due = FALSE, !.latch = FALSE,
       !.tick = IF s.phase = "cleanup" THEN 0 ELSE @,
       !.cycles = IF s.phase = "cleanup" THEN @ + 1 ELSE @,
       !.attempts = @ + 1, !.steps = @ + 1,
       !.postSteps = IF s.host \in {"rooted", "unrooted"} THEN @ + 1 ELSE @,
       !.unsafeRoot = @ \/ (s.host = "unrooted"),
       !.nested = @ \/ (s.host = "guest"), !.status = "ready",
       !.witness = IF s.phase = "cleanup" /\ s.witness = 3 THEN 4 ELSE @,
       !.event = IF s.phase = "cleanup" THEN "Completed" ELSE "Step"]
RetryableError ==
  /\ AttemptAllowed /\ s.errors > 0
  /\ s' = [s EXCEPT !.errors = @ - 1, !.budget = 0, !.latch = TRUE,
       !.attempts = @ + 1, !.status = "retry",
       !.unsafeRoot = @ \/ (s.host = "unrooted"),
       !.nested = @ \/ (s.host = "guest"), !.witness = 1, !.event = "MaintenanceError"]
PinnedBackpressure ==
  /\ AttemptAllowed /\ s.phase = "cleanup" /\ s.pinned
  /\ s' = [s EXCEPT !.budget = 0, !.latch = TRUE,
       !.status = "pinned", !.event = "PinnedBackpressure"]
ReleasePin ==
  /\ s.pinned /\ s.host # "down"
  /\ s' = [s EXCEPT !.pinned = FALSE, !.event = "ReleasePin"]
Crash ==
  /\ s.host = "boundary" /\ s.crashes > 0
  /\ s' = [s EXCEPT !.host = "down", !.crashes = @ - 1,
       !.phase = "idle", !.cursor = 0, !.due = FALSE, !.tick = 0,
       !.latch = FALSE, !.budget = 1, !.status = "restart",
       !.witness = IF s.witness = 1 THEN 2 ELSE 0, !.event = "Crash"]
Recover ==
  /\ s.host = "down"
  /\ s' = [s EXCEPT !.host = "boundary",
       !.phase = IF Fault = "forget-intent" THEN "idle" ELSE s.durable,
       !.cursor = IF Fault = "forget-intent" THEN 0 ELSE s.savedCursor,
       !.latch = s.durable # "idle", !.status = "ready",
       !.witness = IF s.witness = 2 THEN 3 ELSE @, !.event = "Recover"]

Maintenance == Step \/ RetryableError \/ PinnedBackpressure
Next == Begin \/ Commit \/ RootReturn \/ Deliver \/ Refuse \/ Poll
     \/ Maintenance \/ ReleasePin \/ Crash \/ Recover
     \/ (s.host = "boundary" /\ s.next > Calls /\ ~Need /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
BoundaryFairness == Spec /\ WF_vars(Begin) /\ WF_vars(Commit) /\ WF_vars(RootReturn)
  /\ WF_vars(Deliver) /\ WF_vars(Refuse) /\ WF_vars(Maintenance) /\ WF_vars(Recover)
FairSpec == BoundaryFairness /\ WF_vars(Poll) /\ WF_vars(ReleasePin)
NoPollingSpec == BoundaryFairness /\ WF_vars(ReleasePin)
NoPinReleaseSpec == BoundaryFairness /\ WF_vars(Poll)

TypeOK == /\ s.phase \in Phases /\ s.durable \in Phases
  /\ s.host \in {"boundary", "guest", "unrooted", "rooted", "down"}
  /\ s.next \in 1..(Calls + 1) /\ s.cursor \in 0..2 /\ s.savedCursor \in 0..2
  /\ s.budget \in 0..1 /\ s.tick \in 0..Period
  /\ s.committed \subseteq 1..Calls /\ s.success \subseteq 1..Calls
  /\ s.refused \subseteq 1..Calls /\ s.failed \subseteq 1..Calls
  /\ s.roots \subseteq 1..Calls /\ s.steps <= 30 /\ s.attempts <= 31
RootBeforeMaintenance == ~s.unsafeRoot
OuterBoundaryOnly == ~s.nested
CommittedNeverFails == s.failed \cap s.committed = {}
RefusalBeforeExecution == s.refused \cap s.committed = {}
DeliveredRooted == s.success \subseteq s.roots /\ s.success \subseteq s.committed
AdmissionClosed == s.host = "guest" => ~Closed /\ s.durable \notin {"F", "cleanup"}
RecoverySelected == s.host # "down" =>
  s.phase = s.durable \/ (s.phase = "capture" /\ s.durable = "idle")
BoundedPostWork == s.postSteps <= 1
OffersResolved == <>(s.success \cup s.failed \cup s.refused = 1..Calls)
DurableIntentFinishes == (s.durable # "idle") ~> (s.durable = "idle")
NoRecoveredCompletedWitness == s.witness # 4
=============================================================================
