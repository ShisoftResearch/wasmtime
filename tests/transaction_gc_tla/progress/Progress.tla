----------------------------- MODULE Progress -----------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS GraphMode, CacheLimit, DeltaLimit, MaxCrashes, Fault
ASSUME /\ GraphMode \in {"all", "chain"}
       /\ CacheLimit \in 1..3 /\ DeltaLimit \in 1..2
       /\ MaxCrashes \in 0..2
       /\ Fault \in {"none", "cursor-only", "partial-reclaim", "replay-twice"}
Nodes == 1..3
Slots(n) == IF n = 1 THEN 2 ELSE 1
NoEdge == 0

\* All 256 graphs with outdegrees (2,1,1); zero is an empty slot.
\* Root is fixed at object 1. Its outgoing slots are independent, so aliases
\* and self/cross cycles are included. Unreachable objects are also included.
AllGraphs == { [a |-> a, b |-> b, c |-> c, d |-> d] :
                 a \in 0..3, b \in 0..3, c \in 0..3, d \in 0..3 }
Chain == [a |-> 2, b |-> 2, c |-> 3, d |-> 2]
Graphs == IF GraphMode = "all" THEN AllGraphs ELSE {Chain}
Child(g, n, k) == IF n = 1 THEN (IF k = 1 THEN g.a ELSE g.b)
                 ELSE IF n = 2 THEN g.c ELSE g.d
Children(g, n, k) == { Child(g, n, i) : i \in 1..k } \ {NoEdge}
Expand(g, s) == s \cup UNION {Children(g, n, Slots(n)) : n \in s}
Reachable(g) == Expand(g, Expand(g, Expand(g, {1})))

Initial == [seen |-> {1}, done |-> {}, pending |-> {1},
            cursor |-> [n \in Nodes |-> 0], complete |-> FALSE, step |-> 0]
MaxStep == 5 \* Four physical slots plus the completion publication.
ProgressStates == [seen : SUBSET Nodes, done : SUBSET Nodes,
                   pending : SUBSET Nodes, cursor : [Nodes -> 0..2],
                   complete : BOOLEAN, step : 0..MaxStep]

VARIABLES graph, durable, working, journal, mode, dirty, deltas,
          crashes, freed, atomicOK, replayOK
vars == <<graph, durable, working, journal, mode, dirty, deltas,
          crashes, freed, atomicOK, replayOK>>

Init == /\ graph \in Graphs
        /\ durable = Initial /\ working = Initial /\ journal = Initial
        /\ mode = "work" /\ dirty = {} /\ deltas = 0
        /\ crashes = 0 /\ freed = {} /\ atomicOK = TRUE /\ replayOK = TRUE

\* A complete absolute batch image stands for atomic page/cursor/pending
\* deltas, NOT for materializing a full heap in a runtime implementation.
\* One epoch, one writer, one in-flight batch, ordered delivery; journal keeps
\* only the latest batch. Replays include duplicate latest-step delivery.
Install(state, batch) == IF batch.step = state.step + 1 THEN batch ELSE state

Scan(n) ==
  LET k == working.cursor[n] + 1
      child == Child(graph, n, k)
      added == {child} \ {NoEdge}
      touched == {n} \cup (added \ working.seen)
      seen == working.seen \cup added
      done == IF k = Slots(n) THEN working.done \cup {n} ELSE working.done
  IN /\ mode = "work" /\ ~working.complete
     /\ n \in working.pending /\ deltas < DeltaLimit
     /\ Cardinality(dirty \cup touched) <= CacheLimit
     /\ working' = [working EXCEPT !.seen = seen, !.done = done,
                        !.pending = seen \ done, !.cursor[n] = k]
     /\ dirty' = dirty \cup touched /\ deltas' = deltas + 1
     /\ UNCHANGED <<graph, durable, journal, mode, crashes, freed,
                     atomicOK, replayOK>>

Finish == /\ mode = "work" /\ ~working.complete
          /\ working.pending = {} /\ deltas < DeltaLimit
          /\ working' = [working EXCEPT !.complete = TRUE]
          /\ deltas' = deltas + 1
          /\ UNCHANGED <<graph, durable, journal, mode, dirty, crashes,
                          freed, atomicOK, replayOK>>

Prepare == /\ mode = "work" /\ deltas > 0
           /\ working' = [working EXCEPT !.step = durable.step + 1]
           /\ mode' = "prepared"
           /\ UNCHANGED <<graph, durable, journal, dirty, deltas,
                           crashes, freed, atomicOK, replayOK>>

\* The deliberate fault publishes cursors/completion without discoveries.
\* NegativeCursor checks after an actual crash, rather than accepting an
\* error in parsing, evaluation, or deadlock as a successful negative test.
Published == IF Fault = "cursor-only"
             THEN [working EXCEPT !.seen = durable.seen,
                       !.pending = durable.seen \ working.done]
             ELSE working
Publish == /\ mode = "prepared"
           /\ durable' = Install(durable, Published)
           /\ journal' = Published
           /\ atomicOK' = (atomicOK /\ (durable' = working))
           /\ mode' = "uncertain"
           /\ UNCHANGED <<graph, working, dirty, deltas, crashes, freed,
                           replayOK>>

Ack == /\ mode = "uncertain"
       /\ mode' = "work" /\ working' = durable
       /\ dirty' = {} /\ deltas' = 0
       /\ UNCHANGED <<graph, durable, journal, crashes, freed,
                       atomicOK, replayOK>>

\* A committed batch may have no response. No scan is enabled until replay.
LoseReply == /\ mode = "uncertain" /\ mode' = "recovery"
             /\ working' = Initial /\ dirty' = {} /\ deltas' = 0
             /\ UNCHANGED <<graph, durable, journal, crashes, freed,
                             atomicOK, replayOK>>
Crash == /\ mode # "recovery" /\ crashes < MaxCrashes
         /\ mode' = "recovery" /\ working' = Initial
         /\ dirty' = {} /\ deltas' = 0 /\ crashes' = crashes + 1
         /\ UNCHANGED <<graph, durable, journal, freed, atomicOK, replayOK>>

ReplayResult == IF Fault = "replay-twice" /\ journal.step > 0
                  /\ mode = "recovery" /\ crashes > 0
               THEN [durable EXCEPT !.step = @ + 1]
               ELSE Install(durable, journal)
Recover == /\ mode = "recovery"
           /\ durable' = ReplayResult /\ working' = ReplayResult
           /\ replayOK' = (replayOK /\ (ReplayResult = durable))
           /\ mode' = "work"
           /\ UNCHANGED <<graph, journal, dirty, deltas, crashes, freed,
                           atomicOK>>
DuplicateReplay ==
  /\ mode = "work" /\ deltas = 0 /\ journal.step > 0
  /\ durable' = ReplayResult /\ working' = ReplayResult
  /\ replayOK' = (replayOK /\ (ReplayResult = durable))
  /\ UNCHANGED <<graph, journal, mode, dirty, deltas, crashes, freed,
                  atomicOK>>

Reclaim(n) ==
  /\ n \in Nodes \ (durable.seen \cup freed)
  /\ \/ mode = "work" /\ durable.complete
     \/ Fault = "partial-reclaim" /\ mode = "recovery" /\ crashes > 0
  /\ freed' = freed \cup {n}
  /\ UNCHANGED <<graph, durable, working, journal, mode, dirty, deltas,
                  crashes, atomicOK, replayOK>>

ScanOrFinish == (\E n \in Nodes : Scan(n)) \/ Finish
Resolve == Ack \/ LoseReply
Sweep == \E n \in Nodes : Reclaim(n)
Next == ScanOrFinish \/ Prepare \/ Publish \/ Resolve \/ Crash
        \/ Recover \/ DuplicateReplay \/ Sweep
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(ScanOrFinish) /\ WF_vars(Prepare)
            /\ WF_vars(Publish) /\ WF_vars(Resolve) /\ WF_vars(Recover)
            /\ WF_vars(Sweep)

TypeOK == /\ graph \in Graphs
          /\ durable \in ProgressStates /\ working \in ProgressStates
          /\ journal \in ProgressStates
          /\ mode \in {"work", "prepared", "uncertain", "recovery"}
          /\ dirty \subseteq Nodes /\ deltas \in 0..DeltaLimit
          /\ crashes \in 0..MaxCrashes /\ freed \subseteq Nodes
          /\ atomicOK \in BOOLEAN /\ replayOK \in BOOLEAN
Prefix(s) == /\ {1} \subseteq s.seen
             /\ s.done \subseteq s.seen
             /\ s.pending = s.seen \ s.done
             /\ \A n \in Nodes :
                  /\ s.cursor[n] <= Slots(n)
                  /\ (s.cursor[n] > 0 => n \in s.seen)
                  /\ Children(graph, n, s.cursor[n]) \subseteq s.seen
                  /\ (n \in s.done <=> s.cursor[n] = Slots(n))
             /\ (s.complete => s.pending = {})
DurablePrefix == Prefix(durable)
WorkingPrefix == mode # "recovery" => Prefix(working)
CompletionSound == durable.complete => Reachable(graph) \subseteq durable.seen
NoReachableReclaimed == freed \cap Reachable(graph) = {}
ReclaimRequiresCompletion == freed # {} => durable.complete
BoundedBuffers == /\ Cardinality(dirty) <= CacheLimit
                  /\ deltas <= DeltaLimit
                  /\ deltas = 0 => dirty = {}
AtomicCommit == atomicOK /\ durable = journal
IdempotentReplay == replayOK
MarksJustified == /\ durable.seen \subseteq Reachable(graph)
                  /\ working.seen \subseteq Reachable(graph)
\* NegativeCursor deliberately waits for the post-crash durable observation.
RecoveredPrefix == (mode = "recovery" /\ crashes > 0) => DurablePrefix
EventuallyComplete == <>durable.complete
EventuallyReclaimed == <>(freed = Nodes \ Reachable(graph))
=============================================================================
