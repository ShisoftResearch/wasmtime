------------------------ MODULE ParallelMarkBatching ------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Workers, Cap, EdgeLimit, Fault
Nodes == 1..4
Roots == {1}
(* Duplicate edge, fanout, and cycle. E never changes in this model. *)
Edges == [n \in Nodes |-> CASE n = 1 -> <<2,2,3>> [] n = 2 -> <<1>>
                                           [] OTHER -> <<2>>]
AsSet(q) == {q[i] : i \in 1..Len(q)}
Graph == [n \in Nodes |-> AsSet(Edges[n])]
(* Independent fixed-point oracle, unrelated to queue/seen/buffer state. *)
Reach == {n \in Nodes : \A closed \in SUBSET Nodes :
    (Roots \subseteq closed /\ (\A p \in closed : Graph[p] \subseteq closed))
    => n \in closed}
VARIABLE s
vars == <<s>>
Idle == [w \in Workers |-> 0]
Empty == [w \in Workers |-> <<>>]
Init == s = [queue |-> Roots, seen |-> Roots, done |-> {}, active |-> Idle,
    remaining |-> Empty, buffer |-> Empty, prepared |-> [w \in Workers |-> {}],
    staged |-> [w \in Workers |-> FALSE], ticks |-> Idle, read |-> {},
    joined |-> {}, ready |-> FALSE, exported |-> FALSE, marks |-> {},
    imported |-> {}, diskComplete |-> FALSE, status |-> "running",
    fullFlush |-> FALSE, duplicateBatch |-> FALSE]
Running == s.status = "running" /\ ~s.ready
AllIdle == \A w \in Workers : s.active[w] = 0
Buffered == UNION {AsSet(s.buffer[w]) : w \in {v \in Workers : s.active[v] # 0}}
Claim(w,n) == /\ Running /\ w \notin s.joined /\ s.active[w] = 0
    /\ n \in s.queue
    /\ s' = [s EXCEPT !.queue = @ \ {n}, !.active[w] = n,
                      !.remaining[w] = Edges[n], !.ticks[w] = 0]
Read(w) == /\ Running /\ s.active[w] # 0 /\ ~s.staged[w]
    /\ Len(s.remaining[w]) > 0 /\ Len(s.buffer[w]) < Cap
    /\ s.ticks[w] < EdgeLimit
    /\ LET n == Head(s.remaining[w]) IN
       s' = [s EXCEPT !.remaining[w] = Tail(@),
           !.buffer[w] = Append(@,n), !.ticks[w] = @ + 1,
           !.read = @ \cup {n}]
(* Sort/dedup is abstracted to a set; this local step holds no queue lock.
   No further edge read is permitted until its snapshot has been published. *)
Prepare(w) == /\ Running /\ s.active[w] # 0 /\ ~s.staged[w]
    /\ (Len(s.buffer[w]) = Cap \/ s.ticks[w] = EdgeLimit
                                   \/ s.remaining[w] = <<>>)
    /\ s' = [s EXCEPT !.prepared[w] = AsSet(s.buffer[w]), !.staged[w] = TRUE]
(* One atomic queue-lock section: global dedup/enqueue, and, on final flush,
   active decrement. Queue operations by other workers cannot interleave here. *)
Publish(w) == /\ Running /\ s.staged[w]
    /\ LET batch == IF Fault = "DropBuffer" THEN {} ELSE s.prepared[w]
           final == s.remaining[w] = <<>>
       IN s' = [s EXCEPT !.queue = @ \cup (batch \ s.seen),
           !.seen = @ \cup batch, !.buffer[w] = <<>>, !.prepared[w] = {},
           !.staged[w] = FALSE, !.ticks[w] = 0,
           !.done = IF final THEN @ \cup {s.active[w]} ELSE @,
           !.active[w] = IF final THEN 0 ELSE @,
           !.fullFlush = @ \/ Len(s.buffer[w]) = Cap,
           !.duplicateBatch = @ \/ Len(s.buffer[w]) > Cardinality(AsSet(s.buffer[w]))]
BadFinish(w) == /\ Fault = "FinishBeforeFlush" /\ Running
    /\ s.active[w] # 0 /\ s.remaining[w] = <<>> /\ s.buffer[w] # <<>>
    /\ s' = [s EXCEPT !.done = @ \cup {s.active[w]}, !.active[w] = 0]
Quiesce == /\ Running /\ s.queue = {}
    /\ (AllIdle \/ Fault = "IgnoreActive")
    /\ s' = [s EXCEPT !.ready = TRUE]
WorkerJoin(w) == /\ s.ready /\ s.status = "running"
    /\ s.active[w] = 0 /\ w \notin s.joined
    /\ s' = [s EXCEPT !.joined = @ \cup {w}]
Export == /\ s.ready /\ s.status = "running" /\ s.joined = Workers
    /\ ~s.exported
    /\ s' = [s EXCEPT !.exported = TRUE, !.marks = s.seen]
Import(n) == /\ s.exported /\ n \in s.marks \ s.imported
    /\ s' = [s EXCEPT !.imported = @ \cup {n}]
CompleteImport == /\ s.exported /\ s.imported = s.marks /\ ~s.diskComplete
    /\ s' = [s EXCEPT !.diskComplete = TRUE]
Stop(reason) == /\ ~s.exported /\ s.status = "running"
    /\ s' = [s EXCEPT !.status = reason]
AbortWorker(w) == /\ s.status # "running" /\ w \notin s.joined
    /\ s' = [s EXCEPT !.active[w] = 0, !.remaining[w] = <<>>,
        !.buffer[w] = <<>>, !.prepared[w] = {}, !.staged[w] = FALSE,
        !.joined = @ \cup {w}]
Next == (\E w \in Workers, n \in Nodes : Claim(w,n))
    \/ (\E w \in Workers : Read(w) \/ Prepare(w) \/ Publish(w)
                           \/ BadFinish(w) \/ WorkerJoin(w) \/ AbortWorker(w))
    \/ Quiesce \/ Export \/ (\E n \in Nodes : Import(n)) \/ CompleteImport
    \/ Stop("cancelled") \/ Stop("error")
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.queue \subseteq Nodes /\ s.seen \subseteq Nodes
    /\ s.active \in [Workers -> 0..4]
    /\ \A w \in Workers : Len(s.buffer[w]) <= Cap
ReadObligationsOwned == s.status = "running" => s.read \subseteq s.seen \cup Buffered
NoFinishedHidden == s.status = "running" =>
    \A w \in Workers : s.active[w] = 0 => s.buffer[w] = <<>>
UniqueWork == s.status = "running" =>
    /\ s.queue \cap s.done = {}
    /\ \A w \in Workers : s.active[w] # 0 =>
        /\ s.active[w] \notin s.queue \cup s.done
        /\ \A v \in Workers \ {w} : s.active[v] # s.active[w]
SeenSeparate == s.status = "running" =>
    s.seen = s.queue \cup s.done \cup {s.active[w] : w \in {v \in Workers : s.active[v] # 0}}
NoFalseCompletion == s.ready /\ s.status = "running" =>
    AllIdle /\ s.queue = {} /\ (\A w \in Workers : s.buffer[w] = <<>>)
CompletionReachability == s.exported => s.marks = Reach /\ s.done = Reach
NoExportOnError == s.exported => s.status = "running" /\ s.joined = Workers
PartialImportIncomplete == s.diskComplete => s.exported /\ s.imported = Reach
NoParallelWitness == ~(\E w,v \in Workers : w # v /\ s.active[w] # 0 /\ s.active[v] # 0)
NoPartialImportWitness == ~(s.exported /\ s.imported # {} /\ s.imported # s.marks /\ ~s.diskComplete)
NoFinishWitness == ~s.diskComplete
NoFullFlushWitness == ~s.fullFlush
NoDuplicateWitness == ~s.duplicateBatch
NoCancelJoinWitness == ~(s.status = "cancelled" /\ s.joined = Workers)
NoErrorJoinWitness == ~(s.status = "error" /\ s.joined = Workers)
=============================================================================
