------------------------- MODULE CxlPersistence -------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS MaxCrashes, Fault
VARIABLE s
vars == <<s>>
Words == {"d1", "c1", "d2", "c2"}
Word(t, kind) == IF kind = "d" THEN (IF t = 1 THEN "d1" ELSE "d2") ELSE (IF t = 1 THEN "c1" ELSE "c2")
Empty == [w \in Words |-> 0]
Init == s = [visible |-> Empty, durable |-> Empty, pending |-> {},
             pc |-> "data", tx |-> 1, ack |-> {}, crashes |-> 0,
             crashSeen |-> FALSE, recovered |-> FALSE]
WriteData == /\ s.pc = "data"
             /\ s' = [s EXCEPT !.visible[Word(s.tx, "d")] = 1,
                               !.pc = "flushData"]
FlushData == /\ s.pc = "flushData"
             /\ s' = [s EXCEPT !.pending = @ \cup {Word(s.tx, "d")},
                               !.pc = "fenceData"]
FenceData == /\ s.pc = "fenceData"
             /\ (Fault = "skipDataFence" \/ Word(s.tx, "d") \notin s.pending)
             /\ s' = [s EXCEPT !.pc = "commit"]
WriteCommit == /\ s.pc = "commit"
               /\ s' = [s EXCEPT !.visible[Word(s.tx, "c")] = 1,
                                 !.pc = "flushCommit"]
FlushCommit == /\ s.pc = "flushCommit"
               /\ s' = [s EXCEPT !.pending = @ \cup {Word(s.tx, "c")},
                                 !.pc = "fenceCommit"]
FenceCommit == /\ s.pc = "fenceCommit"
               /\ (Fault = "falseFenceAck" \/ s.pending = {})
               /\ s' = [s EXCEPT !.pc = "ack"]
Ack == /\ s.pc = "ack"
       /\ s' = [s EXCEPT !.ack = @ \cup {s.tx},
                         !.pc = IF s.tx = 1 THEN "data" ELSE "done",
                         !.tx = IF s.tx = 1 THEN 2 ELSE 2]
\* Each word is an indivisible persistence unit. Different words, including
\* words in a single cache line, can persist independently. Eviction can issue
\* writeback before an explicit flush; writes are one-shot in this protocol.
Evict == \E w \in Words:
          /\ s.visible[w] # s.durable[w] /\ w \notin s.pending
          /\ s' = [s EXCEPT !.pending = @ \cup {w}]
Drain == \E w \in s.pending:
          s' = [s EXCEPT !.durable[w] = s.visible[w], !.pending = @ \ {w}]
Crash == /\ s.crashes < MaxCrashes
         /\ s' = [s EXCEPT !.visible = s.durable, !.pending = {},
                           !.pc = "recover", !.crashes = @ + 1,
                           !.crashSeen = TRUE, !.recovered = FALSE]
Recover == /\ s.pc = "recover"
           /\ s' = [s EXCEPT !.pc = IF s.durable["c2"] = 1 THEN "done"
                                   ELSE "data",
                             !.tx = IF s.durable["c1"] = 1 THEN 2 ELSE 1,
                             !.recovered = TRUE]
Next == WriteData \/ FlushData \/ FenceData \/ WriteCommit \/ FlushCommit
        \/ FenceCommit \/ Ack \/ Evict \/ Drain \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.visible \in [Words -> 0..1] /\ s.durable \in [Words -> 0..1]
          /\ s.pending \subseteq Words /\ s.ack \subseteq {1, 2}
          /\ s.tx \in {1, 2} /\ s.crashes \in 0..MaxCrashes
NoPartialCommit == \A t \in {1, 2}:
                    s.durable[Word(t, "c")] = 1 => s.durable[Word(t, "d")] = 1
AcknowledgedDurable == \A t \in s.ack: s.durable[Word(t, "c")] = 1
RecoveryImage == s.pc = "recover" => s.visible = s.durable /\ s.pending = {}
NeverRecoveredTwice == ~(s.recovered /\ s.crashes = 2 /\ s.pc = "done")
=============================================================================
