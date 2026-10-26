--------------------------- MODULE StableRanges ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none", "positional-shift", "keep-deleted-leaf", "rewrite-unchanged", "wrong-count"}

\* A two-level quotient of the fixed-height radix. Leaf buckets are ID \div 16;
\* index prefixes are bucket \div 16. Other branches are known empty.
Keys == {1, 17, 4096}
Buckets == {0, 1, 256}
Prefixes == {0, 16}
Snapshot(g) == [k \in Keys |->
  CASE k = 1 -> IF g = 0 THEN 1 ELSE 2
    [] k = 17 -> IF g = 2 THEN 1 ELSE 0
    [] OTHER -> 1]
Payload(g, b) == [k \in {i \in Keys : i \div 16 = b} |-> Snapshot(g)[k]]
Live(g, b) == {k \in Keys : k \div 16 = b /\ Snapshot(g)[k] > 0}
Children(ls, prefix) == [b \in {i \in Buckets : i \div 16 = prefix} |-> ls[b]]

VARIABLES generation, leaves, indexes, root, count, writes
vars == <<generation, leaves, indexes, root, count, writes>>
Init == /\ generation = 0
        /\ leaves = [b \in Buckets |-> IF b = 1 THEN 0 ELSE 1]
        /\ indexes = [p \in Prefixes |-> 1]
        /\ root = 1 /\ count = 2 /\ writes = 0

Step ==
  /\ generation < 4
  /\ LET next == generation + 1
         ls == [b \in Buckets |->
           IF Fault = "positional-shift" /\ next = 2 /\ b = 256 THEN next+1
           ELSE IF Fault = "keep-deleted-leaf" /\ next = 3 /\ b = 1 THEN leaves[b]
           ELSE IF Fault = "rewrite-unchanged" /\ next = 4 /\ b = 0 THEN next+1
           ELSE IF Payload(next,b) = Payload(generation,b) THEN leaves[b]
           ELSE IF Live(next,b) = {} THEN 0 ELSE next+1]
         ix == [p \in Prefixes |->
           IF Children(ls,p) = Children(leaves,p) THEN indexes[p]
           ELSE IF \A b \in DOMAIN Children(ls,p) : ls[b] = 0 THEN 0 ELSE next+1]
         rt == IF ix = indexes THEN root ELSE next+1
     IN /\ generation' = next /\ leaves' = ls /\ indexes' = ix /\ root' = rt
        /\ count' = IF Fault = "wrong-count" THEN 0
                    ELSE Cardinality({k \in Keys : Snapshot(next)[k] > 0})
        /\ writes' = Cardinality({b \in Buckets : ls[b] # leaves[b] /\ ls[b] # 0})
                    + Cardinality({p \in Prefixes : ix[p] # indexes[p] /\ ix[p] # 0})
                    + IF rt = root THEN 0 ELSE 1

Spec == Init /\ [][Step]_vars
FairSpec == Spec /\ WF_vars(Step)
TypeOK == /\ generation \in 0..4 /\ leaves \in [Buckets -> 0..5]
          /\ indexes \in [Prefixes -> 0..5] /\ root \in 1..5
          /\ count \in 0..3 /\ writes \in 0..6
UnchangedBranchShared == leaves[256] = 1 /\ indexes[16] = 1
AbsentLinksExact == \A b \in Buckets : (leaves[b] = 0) <=> (Live(generation,b) = {})
EmptyBranchPruned == generation >= 3 => leaves[1] = 0
RootCountExact == count = Cardinality({k \in Keys : Snapshot(generation)[k] > 0})
UnchangedRootReused == generation = 4 => root = 4 /\ writes = 0
ChangedPathBound == writes <= 3
EventuallyUnchangedCheckpoint == <>(generation = 4)
=============================================================================
