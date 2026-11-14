---------------------------- MODULE CxlMasks ----------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANT Fault
VARIABLE s
vars == <<s>>
Bytes == 0..7
Low == 0..3
High == 4..7
Zero == [b \in Bytes |-> 0]
One == [b \in Bytes |-> 1]
EmptyRequest == [mask |-> {}, stamp |-> Zero]
Max2(a,b) == IF a > b THEN a ELSE b
\* One 8-byte atomic completion unit, exact per-byte versions. Values are their
\* versions here (no ABA); 4-byte NT instructions use Low/High masks. A full WB
\* is an older immutable snapshot. Arbitrary completion order is explored.
Init == \E scenario \in {"twoHalves", "oldWB", "cachedNeighbor"}:
 s = [scenario |-> scenario, pc |-> 1,
 visible |-> IF scenario = "twoHalves" THEN Zero ELSE One,
 durable |-> Zero,
 target |-> IF scenario = "oldWB" THEN One ELSE Zero,
 req |-> [i \in 0..2 |-> IF i = 0 /\ scenario = "oldWB"
                         THEN [mask |-> Bytes, stamp |-> One] ELSE EmptyRequest],
 pending |-> IF scenario = "oldWB" THEN {0} ELSE {},
 history |-> <<>>, fenced |-> FALSE, stale |-> FALSE]
IssueNT == /\ s.pc \in 1..2
 /\ LET mask == IF s.pc = 1 THEN Low ELSE High
        value == s.pc + 1
        snapshot == [b \in Bytes |-> IF b \in mask THEN value ELSE s.visible[b]]
    IN s' = [s EXCEPT !.visible = snapshot,
       !.target = [b \in Bytes |-> IF b \in mask THEN value ELSE s.target[b]],
       !.req[s.pc] = [mask |-> mask, stamp |-> snapshot],
       !.pending = @ \cup {s.pc},
       !.pc = IF s.scenario = "cachedNeighbor" THEN 3 ELSE @+1]
\* All mask/snapshot metadata exists at publication, BEFORE any fault hook can
\* drain a request. This atomic IssueNT is the service registration contract.
Complete(i) == /\ i \in s.pending
 /\ LET r == s.req[i]
        mask == IF Fault = "unmaskedNT" /\ i # 0 THEN Bytes ELSE r.mask
        wordMax == Max2(s.durable[0], s.durable[4])
        result == [b \in Bytes |->
          IF b \in mask /\
             (Fault = "staleWB" \/
              r.stamp[b] > (IF Fault = "wordCounter" THEN wordMax ELSE s.durable[b]))
          THEN r.stamp[b] ELSE s.durable[b]]
    IN s' = [s EXCEPT !.durable = result, !.pending = @ \ {i},
         !.history = Append(@, i),
         !.stale = @ \/ (\E b \in Bytes: result[b] < s.durable[b])]
\* Fence waits for all earlier WB/NT requests; no media/GPF and no cached flush.
Fence == /\ s.pc = 3 /\ s.pending = {} /\ ~s.fenced
 /\ s' = [s EXCEPT !.fenced = TRUE]
Next == IssueNT \/ (\E i \in 0..2: Complete(i)) \/ Fence
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.visible \in [Bytes -> 0..3] /\ s.durable \in [Bytes -> 0..3]
 /\ s.target \in [Bytes -> 0..3] /\ s.pending \subseteq 0..2
 /\ Len(s.history) <= 3
NoUnrequestedPromotion == \A b \in Bytes: s.durable[b] <= s.target[b]
NoResurrection == ~s.stale
FenceComplete == s.fenced => s.durable = s.target
CachedNeighborUntouched == s.scenario = "cachedNeighbor" =>
                              (\A b \in High: s.durable[b] = 0)
NoReverseWitness == ~(s.scenario = "twoHalves" /\ s.fenced
                      /\ s.history = <<2,1>> /\ s.durable = s.target)
NoStaleWBWitness == ~(s.scenario = "oldWB" /\ s.fenced
                      /\ s.history = <<2,0,1>> /\ s.durable = s.target)
NoNeighborWitness == ~(s.scenario = "cachedNeighbor" /\ s.fenced
                       /\ s.durable[0] = 2 /\ s.durable[4] = 0
                       /\ s.visible[4] = 1)
=============================================================================
