-------------------------- MODULE ParallelSnapshot --------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Workers, WholeCohort, Mvcc, MaxCommits, MaxCrashes, Fault
Nodes == 1..6
Old == 1..5
ERoots == {1}
EGraph == [n \in Nodes |-> CASE n = 1 -> {2,3} [] n = 2 -> {1}
                                  [] n = 3 -> {2} [] n = 4 -> {5}
                                  [] OTHER -> {}]
(* Independent oracle: intersection of all edge-closed supersets. It never
   reads worker marks, queue, imported pages, or the delta set. *)
Reach(g, roots) == {n \in Nodes : \A closed \in SUBSET Nodes :
                    (roots \subseteq closed /\ (\A p \in closed : g[p] \subseteq closed))
                    => n \in closed}
Idle == [w \in Workers |-> 0]
EmptyEdges == [w \in Workers |-> {}]
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "trace", graph |-> EGraph, roots |-> ERoots,
             allocated |-> Old, held |-> ERoots, delta |-> {}, commits |-> 0,
             queue |-> ERoots, seen |-> ERoots, done |-> {}, flight |-> Idle,
             remaining |-> EmptyEdges, box |-> Idle, imported |-> {},
             durable |-> {}, ready |-> FALSE, diskComplete |-> FALSE,
             sealed |-> FALSE, keep |-> {}, freed |-> {}, pinned |-> TRUE,
             generation |-> [n \in Nodes |-> 1], crashes |-> 0,
             overlapped |-> FALSE, parallel |-> FALSE, recoveryKind |-> "none", lastCrash |-> "none", subsetRecovered |-> FALSE]
AllIdle == \A w \in Workers : s.flight[w] = 0
Open == s.phase = "trace"
Claim(w,n) == /\ Open /\ ~s.ready /\ s.flight[w] = 0 /\ n \in s.queue
              /\ s' = [s EXCEPT !.queue = @ \ {n}, !.flight[w] = n,
                       !.remaining[w] = EGraph[n],
                       !.parallel = @ \/ (\E v \in Workers : s.flight[v] # 0)]
ReadEdge(w,n) == /\ Open /\ ~s.ready /\ s.flight[w] # 0
                 /\ s.box[w] = 0 /\ n \in s.remaining[w]
                 /\ s' = [s EXCEPT !.remaining[w] = @ \ {n}, !.box[w] = n]
PublishEdge(w) == /\ Open /\ ~s.ready /\ s.box[w] # 0
                    /\ LET n == s.box[w] IN
                       s' = [s EXCEPT !.queue = IF Fault = "DropEdge" THEN @
                                                  ELSE @ \cup ({n} \ s.seen),
                                      !.seen = IF Fault = "DropEdge" THEN @ ELSE @ \cup {n},
                                      !.box[w] = 0]
Finish(w) == /\ Open /\ ~s.ready /\ s.flight[w] # 0
             /\ s.remaining[w] = {} /\ s.box[w] = 0
             /\ s' = [s EXCEPT !.done = @ \cup {s.flight[w]}, !.flight[w] = 0]
TraceComplete == /\ Open /\ ~s.ready /\ s.queue = {}
                 /\ (AllIdle \/ Fault = "IgnoreFlight")
                 /\ s' = [s EXCEPT !.ready = TRUE]
(* Import and its durable flush interleave with workers and application commits.
   Imported entries are DONE, but diskComplete remains false. *)
Import(n) == /\ Open /\ n \in s.done \ s.imported
             /\ s' = [s EXCEPT !.imported = @ \cup {n}]
FlushMark(n) == /\ Open /\ n \in s.imported \ s.durable
                /\ s' = [s EXCEPT !.durable = @ \cup {n}]
CompleteImport == /\ Open /\ s.ready
                  /\ (s.durable = s.done \/ Fault = "SkipImport")
                  /\ s' = [s EXCEPT !.diskComplete = TRUE, !.phase = "closing"]
ReadMutator(n) == /\ Open /\ n \in s.allocated \ s.held
                  /\ \E p \in s.held : n \in (s.graph[p] \cup
                                                 IF Mvcc THEN EGraph[p] ELSE {})
                  /\ s' = [s EXCEPT !.held = @ \cup {n}]
Delta(changed, allocated) == IF WholeCohort THEN allocated ELSE changed
(* Delete an E edge while a marker may own it; the E version is unchanged. *)
DeleteEdge == /\ Open /\ s.commits < MaxCommits /\ s.graph[1] = {2,3}
              /\ s' = [s EXCEPT !.graph[1] = {3}, !.commits = @ + 1,
                       !.delta = @ \cup Delta({1},s.allocated),
                       !.overlapped = @ \/ ~AllIdle]
(* Publish an allocation pointing to an old object acquired by an admitted read. *)
PublishNew == /\ Open /\ s.commits < MaxCommits /\ 6 \notin s.allocated
              /\ 2 \in s.held
              /\ s' = [s EXCEPT !.graph[6] = {2}, !.roots = {6},
                       !.allocated = @ \cup {6}, !.held = @ \cup {6},
                       !.delta = @ \cup Delta({6},s.allocated \cup {6}),
                       !.commits = @ + 1, !.overlapped = @ \/ ~AllIdle]
Retarget == /\ Open /\ s.commits < MaxCommits /\ 6 \in s.held /\ s.graph[1] # {6}
            /\ s' = [s EXCEPT !.graph[1] = {6}, !.roots = {1},
                     !.delta = @ \cup Delta({1},s.allocated),
                     !.commits = @ + 1, !.overlapped = @ \/ ~AllIdle]
(* Root 1 and foreign object 4 are changed/kept, but its old descendant 5 is
   not. Checking only current roots and changed IDs cannot catch this. *)
ForeignReference == /\ Fault = "ForeignReference" /\ Open
                    /\ s.commits < MaxCommits
                    /\ s' = [s EXCEPT !.graph[1] = {4}, !.roots = {1},
                             !.delta = @ \cup Delta({1,4},s.allocated),
                             !.commits = @ + 1]
PrepareF == /\ s.phase = "closing"
            /\ s' = [s EXCEPT !.keep = s.durable \cup
                          (IF Fault = "OmitDelta" THEN {} ELSE s.delta),
                              !.phase = "prepared"]
SealF == /\ s.phase = "prepared"
         /\ s' = [s EXCEPT !.sealed = TRUE, !.phase = "reclaim", !.pinned = FALSE]
Reclaim(n) == /\ s.phase = "reclaim" /\ s.sealed /\ n \in s.allocated \ (s.keep \cup s.freed)
              /\ s' = [s EXCEPT !.freed = @ \cup {n}, !.generation[n] = @ + 1]
End == /\ s.phase = "reclaim" /\ s.allocated \ s.keep = s.freed
       /\ s' = [s EXCEPT !.phase = "done"]
Crash == /\ s.phase \in {"trace","closing","prepared","reclaim","done"}
         /\ s.crashes < MaxCrashes
         /\ s' = [s EXCEPT !.phase = "crashed", !.crashes = @ + 1, !.lastCrash = s.phase,
                  !.queue = {}, !.seen = {}, !.done = {}, !.flight = Idle,
                  !.remaining = EmptyEdges, !.box = Idle, !.imported = {}, !.ready = FALSE]
Recover == /\ s.phase = "crashed"
           /\ IF s.sealed THEN s' = [s EXCEPT !.phase = "reclaim", !.recoveryKind = "sealed"]
              ELSE IF s.diskComplete THEN
                s' = [s EXCEPT !.phase = "closing", !.recoveryKind = "complete"]
              ELSE IF Fault = "ResumeSubset" THEN
                s' = [s EXCEPT !.phase = "closing", !.diskComplete = TRUE,
                               !.recoveryKind = "incomplete"]
              ELSE s' = [s EXCEPT !.phase = "trace", !.queue = ERoots,
                         !.seen = ERoots, !.imported = s.durable,
                         !.keep = {}, !.pinned = TRUE, !.recoveryKind = "incomplete",
                         !.subsetRecovered = @ \/ (s.durable # {})]
(* Graceful cancellation keeps the source lease until every worker acknowledges. *)
Cancel == /\ Open /\ s' = [s EXCEPT !.phase = "cancelling"]
CancelWorker(w) == /\ s.phase = "cancelling" /\ s.flight[w] # 0
                   /\ s' = [s EXCEPT !.flight[w] = 0, !.remaining[w] = {}, !.box[w] = 0]
Join == /\ s.phase = "cancelling" /\ AllIdle
        /\ s' = [s EXCEPT !.phase = "aborted", !.pinned = FALSE]
BadRelease == /\ Fault = "ReleasePin" /\ s.phase = "cancelling" /\ ~AllIdle
              /\ s' = [s EXCEPT !.pinned = FALSE]
BadReuse == /\ Fault = "ReuseGeneration" /\ Open /\ ~AllIdle
            /\ \E w \in Workers : s.flight[w] # 0 /\
                 s' = [s EXCEPT !.generation[s.flight[w]] = 2]
Next == (\E w \in Workers, n \in Nodes : Claim(w,n) \/ ReadEdge(w,n))
        \/ (\E w \in Workers : PublishEdge(w) \/ Finish(w) \/ CancelWorker(w))
        \/ (\E n \in Nodes : Import(n) \/ FlushMark(n) \/ ReadMutator(n) \/ Reclaim(n))
        \/ TraceComplete \/ CompleteImport \/ DeleteEdge \/ PublishNew \/ Retarget
        \/ ForeignReference \/ PrepareF \/ SealF \/ End \/ Crash \/ Recover
        \/ Cancel \/ Join \/ BadRelease \/ BadReuse
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.queue \subseteq Nodes /\ s.done \subseteq Nodes
          /\ s.durable \subseteq Nodes /\ s.keep \subseteq Nodes
          /\ s.flight \in [Workers -> 0..6] /\ s.box \in [Workers -> 0..6]
SourceProtected == \A w \in Workers : s.flight[w] # 0 =>
                       s.pinned /\ s.generation[s.flight[w]] = 1
WorkersDrained == s.ready => AllIdle /\ s.queue = {}
FReachable == s.sealed => Reach(s.graph,s.roots \cup s.held) \subseteq s.keep
NeverFreeReachable == s.freed \cap Reach(s.graph,s.roots \cup s.held) = {}
NoEarlyFree == ~s.sealed => s.freed = {}
(* Coverage checks intentionally negate witnesses; counterexamples are wanted. *)
NoOverlapWitness == ~s.overlapped
NoParallelWitness == ~s.parallel
NoFinishWitness == s.phase # "done"
NoRecoveryFinishWitness == ~(s.recoveryKind = "incomplete" /\ s.phase = "done")
NoCompletedRecoveryWitness == ~(s.recoveryKind = "complete" /\ s.phase = "done")
NoSealedRecoveryWitness == ~(s.recoveryKind = "sealed" /\ s.phase = "done")
NoSubsetRecoveryWitness == ~(s.subsetRecovered /\ s.phase = "done")
NoPreparedRecoveryWitness == ~(s.lastCrash = "prepared" /\ s.phase = "done")
NoReclaimRecoveryWitness == ~(s.lastCrash = "reclaim" /\ s.phase = "done")
CompletedESound == s.diskComplete => Reach(EGraph,ERoots) \subseteq s.durable
=============================================================================
