------------------------ MODULE StripedMappingCell ------------------------
(* Striped byte-access exclusion (ByteAccessStripes, 2026-11-28). The
   backing is cut into granules of GranuleBytes bytes; granule g maps to
   stripe g % Stripes. An access takes the stripe of every granule its byte
   range touches, one stripe per step in ascending order, in one of three
   classes: "write" (a non-atomic copy into the mapping, alone on a stripe),
   "read" (a non-atomic copy out of it or a borrow, shared with reads) and
   "cell" (an atomic cell access, shared with cell accesses). A waiting
   write stops new reads and cell accesses of its stripe; a waiting cell
   access stops new reads. Each access runs once: idle, acquiring, in, done.

   NoRace: two accesses in progress whose byte ranges overlap are both
   atomic or both reads (no data race). Deadlock checking (with a terminal
   stutter once every access is done) covers the stepwise acquisition and
   the waiting rules. Variants: FirstOnly locks only the stripe of an
   access's first granule (must violate NoRace); ReadsExclusive = TRUE is
   the earlier rule (reads alone on a stripe, like writes) and must pass;
   SymmetricWait = TRUE also lets waiting reads stop new cell accesses, and
   must deadlock (a read and a cell access each waiting for the other);
   Hashed = TRUE maps granules to stripes by another fixed function, as the
   runtime's hash does, and must pass. *)
EXTENDS Integers, FiniteSets, Sequences
CONSTANTS FirstOnly, ReadsExclusive, SymmetricWait, Hashed

(* Bytes 0..11, granules of 4 bytes (0..2), 2 stripes: granules 0 and 2
   share stripe 0. w1 [0,1] and w2 [8,11] are disjoint writes on one
   stripe; w3 [2,9] is a write over every granule; r1 [0,3] and r2 [2,9]
   are reads (r2 over every granule); a1 and a2 are atomic accessors of the
   cell [4,5], a3 of the cell [0,1]. *)
GranuleBytes == 4
Stripes == 2
Procs == {"w1", "w2", "w3", "r1", "r2", "a1", "a2", "a3"}
Lo == [p \in Procs |-> CASE p = "w1" -> 0 [] p = "w2" -> 8 [] p = "w3" -> 2
                        [] p = "r1" -> 0 [] p = "r2" -> 2
                        [] p \in {"a1", "a2"} -> 4 [] p = "a3" -> 0]
Hi == [p \in Procs |-> CASE p = "w1" -> 1 [] p = "w2" -> 11 [] p = "w3" -> 9
                        [] p = "r1" -> 3 [] p = "r2" -> 9
                        [] p \in {"a1", "a2"} -> 5 [] p = "a3" -> 1]
Class == [p \in Procs |-> CASE p \in {"w1", "w2", "w3"} -> "write"
                           [] p \in {"r1", "r2"} -> "read"
                           [] OTHER -> "cell"]
\* The class a stripe sees: the earlier rule treated reads as writes.
Eff(p) == IF ReadsExclusive /\ Class[p] = "read" THEN "write" ELSE Class[p]

Granules(p) == (Lo[p] \div GranuleBytes) .. (Hi[p] \div GranuleBytes)
\* Hashed: any fixed granule-to-stripe map (the runtime hashes granules);
\* here granules 0, 1, 2 map to stripes 1, 0, 1.
StripeOf(g) == IF Hashed THEN (g + 1) % Stripes ELSE g % Stripes
StripeSet(p) ==
  IF FirstOnly THEN {StripeOf(Lo[p] \div GranuleBytes)}
  ELSE {StripeOf(g) : g \in Granules(p)}
RECURSIVE SortedSeq(_)
SortedSeq(S) == IF S = {} THEN <<>>
                ELSE LET m == CHOOSE x \in S : \A y \in S : x <= y
                     IN <<m>> \o SortedSeq(S \ {m})
Order(p) == SortedSeq(StripeSet(p))

VARIABLES pc, next, holders, waiting
vars == <<pc, next, holders, waiting>>
S == 0..Stripes-1

Init == /\ pc = [p \in Procs |-> "idle"]
        /\ next = [p \in Procs |-> 1]
        /\ holders = [s \in S |-> {}]
        /\ waiting = [s \in S |-> {}]

HeldBy(s, c) == {q \in holders[s] : Eff(q) = c}
WaitingFor(s, c) == {q \in waiting[s] : Eff(q) = c}
Admits(p, s) ==
  CASE Eff(p) = "write" -> holders[s] = {}
    [] Eff(p) = "cell"  -> HeldBy(s, "write") = {} /\ HeldBy(s, "read") = {}
                           /\ WaitingFor(s, "write") = {}
                           /\ (SymmetricWait => WaitingFor(s, "read") = {})
    [] Eff(p) = "read"  -> HeldBy(s, "write") = {} /\ HeldBy(s, "cell") = {}
                           /\ WaitingFor(s, "write") = {} /\ WaitingFor(s, "cell") = {}
Current(p) == Order(p)[next[p]]
Acquiring(p) == pc[p] \in {"idle", "acquiring"} /\ next[p] <= Len(Order(p))

\* Not admitted: count as waiting (writes and cell accesses only; reads
\* have no waiting priority).
Register(p) ==
  /\ Acquiring(p) /\ ~Admits(p, Current(p)) /\ p \notin waiting[Current(p)]
  /\ (Eff(p) # "read" \/ SymmetricWait)
  /\ waiting' = [waiting EXCEPT ![Current(p)] = @ \union {p}]
  /\ UNCHANGED <<pc, next, holders>>
Acquire(p) ==
  /\ Acquiring(p) /\ Admits(p, Current(p))
  /\ holders' = [holders EXCEPT ![Current(p)] = @ \union {p}]
  /\ waiting' = [waiting EXCEPT ![Current(p)] = @ \ {p}]
  /\ next' = [next EXCEPT ![p] = @ + 1]
  /\ pc' = [pc EXCEPT ![p] = IF next[p] = Len(Order(p)) THEN "in" ELSE "acquiring"]
Release(p) ==
  /\ pc[p] = "in"
  /\ holders' = [s \in S |-> holders[s] \ {p}]
  /\ pc' = [pc EXCEPT ![p] = "done"]
  /\ UNCHANGED <<next, waiting>>
Terminated == /\ \A p \in Procs : pc[p] = "done"
              /\ UNCHANGED vars

Next == (\E p \in Procs : Register(p) \/ Acquire(p) \/ Release(p)) \/ Terminated
Spec == Init /\ [][Next]_vars

Overlap(p, q) == Lo[p] <= Hi[q] /\ Lo[q] <= Hi[p]
NoRace == \A p, q \in Procs :
  (p # q /\ pc[p] = "in" /\ pc[q] = "in" /\ Overlap(p, q))
    => \/ (Class[p] = "cell" /\ Class[q] = "cell")
       \/ (Class[p] = "read" /\ Class[q] = "read")

\* Witnesses (expected to be violated): a write and an access of another
\* stripe run at once, two atomic accessors of one cell run at once, two
\* overlapping reads run at once.
WitnessDisjointCopies == ~(pc["w1"] = "in" /\ pc["a1"] = "in")
WitnessSharedCell == ~(pc["a1"] = "in" /\ pc["a2"] = "in")
WitnessSharedRead == ~(pc["r1"] = "in" /\ pc["r2"] = "in")
=============================================================================
