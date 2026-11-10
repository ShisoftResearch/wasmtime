-------------------------- MODULE SingleVersionGc --------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none", "overwrite-e", "gc-current", "app-e", "stale-final", "lost-abort-undo"}

\* One Store, two ordinary single-version commit attempts. There are no
\* application snapshot leases or timestamp-based application reads.
Objects == {1,2}
Records == 1..4
Initial == [o \in Objects |-> o]
Object(r) == IF r \in {1,3} THEN 1 ELSE 2
Value(r) == IF r <= 2 THEN 10 ELSE 20
Edge(r) == IF r = 1 THEN 2 ELSE 0
EmptyProgress == [cursor |-> 0, marked |-> {1}]
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "capture", tx |-> "idle", step |-> 0,
  current |-> Initial, durable |-> Initial, physical |-> {1,2},
  values |-> [r \in Records |-> Value(r)], edges |-> [r \in Records |-> Edge(r)],
  context |-> Initial, contextDurable |-> FALSE, pins |-> FALSE,
  cp |-> EmptyProgress, work |-> EmptyProgress, requested |-> FALSE,
  aborts |-> 0, crashes |-> 0, recoveries |-> 0,
  keep |-> {}, final |-> Initial, authority |-> FALSE,
  badApp |-> FALSE, badGraph |-> FALSE, lateWriter |-> FALSE,
  event |-> "Init"]

Inactive == s.tx = "idle"
Candidate == 3 + s.step
Delta == {o \in Objects : s.current[o] # s.context[o]}

Capture == /\ s.phase = "capture"
  /\ s' = [s EXCEPT !.context = s.durable, !.contextDurable = TRUE,
    !.pins = TRUE, !.phase = "mark", !.event = "Capture"]
Begin == /\ s.phase = "mark" /\ Inactive /\ ~s.requested
  /\ s.cp.cursor < 2 /\ s.step < 2
  /\ s' = [s EXCEPT !.tx = "private", !.event = "Begin"]
Prepare == /\ s.tx = "private"
  /\ s' = [s EXCEPT !.physical = @ \cup {Candidate},
    !.current[Object(Candidate)] = Candidate,
    !.tx = "prepared", !.event = "Prepare"]
Commit == /\ s.tx = "prepared"
  /\ LET o == Object(Candidate)
     IN s' = [s EXCEPT !.durable[o] = Candidate, !.tx = "accepted",
       !.values[s.context[o]] = IF Fault = "overwrite-e" THEN Value(Candidate) ELSE @,
       !.edges[s.context[o]] = IF Fault = "overwrite-e" THEN Edge(Candidate) ELSE @,
       !.lateWriter = (@ \/ s.recoveries > 0), !.event = "Commit"]
Publish == /\ s.tx = "accepted"
  /\ s' = [s EXCEPT !.current = s.durable, !.tx = "idle",
    !.step = @ + 1, !.event = "Publish"]
Abort == /\ s.tx \in {"private","prepared"} /\ s.aborts = 0
  /\ s' = [s EXCEPT !.tx = "idle", !.aborts = 1,
    !.current = IF Fault = "lost-abort-undo" THEN @ ELSE s.durable,
    !.event = "Abort"]
ReadApplication == /\ Inactive /\ s.phase \in {"mark","done"}
  /\ LET selected == IF Fault = "app-e" THEN s.context ELSE s.current
     IN s' = [s EXCEPT !.badApp = (@ \/ selected # s.durable), !.event = "ReadApplication"]

Request == /\ s.phase = "mark" /\ ~s.requested
  /\ s' = [s EXCEPT !.requested = TRUE, !.event = "Request"]
Scan == /\ s.phase = "mark" /\ Inactive /\ s.requested /\ s.cp.cursor < 2
  /\ LET o == s.cp.cursor + 1
         r == IF Fault = "gc-current" THEN s.current[o] ELSE s.context[o]
         bad == r # s.context[o] \/ r \notin s.physical
                \/ s.values[r] # Value(s.context[o]) \/ s.edges[r] # Edge(s.context[o])
         target == s.edges[r]
     IN s' = [s EXCEPT !.work = [cursor |-> s.cp.cursor + 1,
         marked |-> s.cp.marked \cup ({target} \ {0})],
       !.badGraph = (@ \/ bad), !.phase = "checkpoint", !.event = "Scan"]
Checkpoint == /\ s.phase = "checkpoint" /\ Inactive
  /\ s' = [s EXCEPT !.cp = s.work, !.phase = "mark",
    !.requested = FALSE, !.event = "Checkpoint"]
Close == /\ s.phase = "mark" /\ Inactive /\ s.cp.cursor = 2
  /\ s' = [s EXCEPT !.requested = TRUE, !.phase = "closing", !.event = "Close"]
Seal == /\ s.phase = "closing" /\ Inactive
  /\ s' = [s EXCEPT !.keep = s.cp.marked \cup Delta,
    !.final = IF Fault = "stale-final" THEN s.context ELSE s.current,
    !.authority = TRUE, !.phase = "sealed", !.event = "Seal"]
Reclaim == /\ s.phase = "sealed" /\ Inactive /\ s.authority
  /\ s' = [s EXCEPT !.physical = {s.final[o] : o \in s.keep},
    !.pins = FALSE, !.phase = "done", !.event = "Reclaim"]

Crash == /\ s.phase \notin {"capture","done","recovery"} /\ s.crashes = 0
  /\ s' = [s EXCEPT !.phase = "recovery", !.tx = "idle",
    !.work = EmptyProgress, !.requested = TRUE, !.crashes = 1,
    !.event = "Crash"]
Recover == /\ s.phase = "recovery"
  /\ s' = [s EXCEPT !.current = s.durable, !.work = s.cp,
    !.step = Cardinality({r \in {3,4} : r \in {s.durable[o] : o \in Objects}}),
    !.phase = IF s.authority THEN "sealed" ELSE "mark",
    !.requested = FALSE, !.recoveries = @ + 1, !.event = "Recover"]

TxEnds == Prepare \/ Commit \/ Publish \/ Abort
Maintenance == Capture \/ Scan \/ Checkpoint \/ Close \/ Seal \/ Reclaim \/ Recover
Next == Begin \/ TxEnds \/ ReadApplication \/ Request \/ Maintenance \/ Crash
     \/ (s.phase = "done" /\ UNCHANGED s)
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(TxEnds) /\ WF_vars(Request) /\ WF_vars(Maintenance)

TypeOK == /\ s.current \in [Objects -> Records] /\ s.durable \in [Objects -> Records]
  /\ s.context \in [Objects -> Records] /\ s.final \in [Objects -> Records]
  /\ s.phase \in {"capture","mark","checkpoint","closing","sealed","done","recovery"}
  /\ s.tx \in {"idle","private","prepared","accepted"} /\ s.step \in 0..2
  /\ s.cp.cursor \in 0..2 /\ s.work.cursor \in 0..2
  /\ s.cp.marked \subseteq Objects /\ s.work.marked \subseteq Objects
  /\ s.keep \subseteq Objects /\ s.physical \subseteq Records
  /\ s.aborts \in 0..1 /\ s.crashes \in 0..1 /\ s.recoveries \in 0..1
ApplicationReadsCurrent == ~s.badApp
IdleCurrentMatchesAccepted == Inactive /\ s.phase # "recovery" => s.current = s.durable
GraphReadsE == ~s.badGraph
RetainedE == s.pins =>
  /\ {s.context[o] : o \in Objects} \subseteq s.physical
  /\ \A o \in Objects : s.values[s.context[o]] = Value(s.context[o])
       /\ s.edges[s.context[o]] = Edge(s.context[o])
CurrentAvailable == {s.durable[o] : o \in Objects} \subseteq s.physical
LatestFinal == s.authority => s.final = s.durable
ExclusiveClosing == s.phase \in {"closing","sealed","done"} => Inactive
EventuallyDone == <>(s.phase = "done")
NoWriterWitness == ~(s.phase = "done" /\ s.lateWriter /\ s.aborts = 1)
=============================================================================
