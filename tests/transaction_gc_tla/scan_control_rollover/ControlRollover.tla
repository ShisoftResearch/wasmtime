-------------------------- MODULE ControlRollover --------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none", "EarlyCommit", "DropCut", "DropProgress", "DropShared",
                 "FreeUncertain", "ForgetReceipt", "ReuseCurrent", "OldChain"}
VARIABLE s
vars == <<s>>
Pages(e) == CASE e = 1 -> {1} [] e = 2 -> {1,2} [] OTHER -> {2,3}
Max(xs) == CHOOSE x \in xs : \A y \in xs : x >= y
Cut(e) == IF Fault = "DropCut" /\ e = 3 THEN 1 ELSE e
Progress(e) == IF Fault = "DropProgress" /\ e = 3 THEN 1 ELSE e
Init == s = [next |-> 2, manifests |-> {1}, pages |-> {1},
  generations |-> [p \in 1..3 |-> 1], head |-> 1, committed |-> 1,
  pending |-> FALSE, rejected |-> FALSE, retired |-> {},
  mode |-> "run", chosen |-> 0, recovered |-> FALSE, valid |-> TRUE]
Working == s.mode = "run" /\ ~s.pending
WritePages ==
  /\ Working /\ s.next <= 3 /\ ~Pages(s.next) \subseteq s.pages
  /\ s' = [s EXCEPT !.pages = @ \cup Pages(s.next)]
Publish ==
  /\ Working /\ s.next <= 3
  /\ Pages(s.next) \subseteq s.pages \/ Fault = "EarlyCommit"
  /\ \E accepted \in BOOLEAN :
    /\ accepted \/ ~s.rejected
    /\ s' = [s EXCEPT !.pending = TRUE, !.rejected = @ \/ ~accepted,
      !.manifests = IF accepted THEN @ \cup {s.next} ELSE @,
      !.committed = IF accepted THEN s.next ELSE @]
Resolve ==
  /\ s.mode = "run" /\ s.pending
  /\ s' = [s EXCEPT !.pending = FALSE,
      !.head = IF s.next \in s.manifests THEN s.next ELSE @,
      !.next = IF s.next \in s.manifests THEN @+1 ELSE @]
RetireManifest ==
  /\ Working
  /\ \E e \in s.manifests :
    /\ e < s.head \/ Fault = "ForgetReceipt"
    /\ s' = [s EXCEPT !.manifests = @ \ {e}, !.retired = @ \cup {e}]
RetirePage ==
  /\ s.mode = "run"
  /\ ~s.pending \/ Fault = "FreeUncertain"
  /\ \E p \in s.pages :
    /\ p \notin Pages(s.head) \/ (Fault = "DropShared" /\ p = 1 /\ s.head = 2)
    /\ s' = [s EXCEPT !.pages = @ \ {p}]
Reuse ==
  /\ Working
  /\ \E p \in 1..3 :
    /\ s.generations[p] = 1
    /\ (p \notin s.pages /\ s.next = 4) \/ Fault = "ReuseCurrent"
    /\ s' = [s EXCEPT !.generations[p] = 2]
Crash ==
  /\ s.mode = "run"
  /\ s' = [s EXCEPT !.mode = "scan", !.head = 0, !.pending = FALSE]
Discover ==
  /\ s.mode = "scan"
  /\ s' = [s EXCEPT !.mode = "validate",
      !.chosen = IF s.manifests = {} THEN 0 ELSE Max(s.manifests)]
Validate ==
  /\ s.mode = "validate"
  /\ LET e == s.chosen
         readable == IF e = 0 THEN FALSE ELSE
           /\ Pages(e) \subseteq s.pages
           /\ \A p \in Pages(e) : s.generations[p] = 1
           /\ Fault # "OldChain" \/ e = 1 \/ e-1 \in s.manifests
     IN s' = [s EXCEPT !.mode = "done", !.recovered = TRUE,
          !.valid = readable]
Next == WritePages \/ Publish \/ Resolve \/ RetireManifest \/ RetirePage \/ Reuse
        \/ Crash \/ Discover \/ Validate
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.next \in 2..4 /\ s.manifests \subseteq 1..3 /\ s.pages \subseteq 1..3
  /\ s.generations \in [1..3 -> 1..2] /\ s.head \in 0..3 /\ s.committed \in 1..3
  /\ s.pending \in BOOLEAN /\ s.rejected \in BOOLEAN /\ s.retired \subseteq 1..3
  /\ s.mode \in {"run","scan","validate","done"} /\ s.chosen \in 0..3
  /\ s.recovered \in BOOLEAN /\ s.valid \in BOOLEAN
LatestReceiptExists == s.committed \in s.manifests
LatestDependenciesDurable == /\ Pages(s.committed) \subseteq s.pages
  /\ \A p \in Pages(s.committed) : s.generations[p] = 1
RecoveryComplete == s.recovered => s.valid /\ s.chosen = s.committed
RecoveredFacts == s.recovered /\ s.valid =>
  Cut(s.chosen) = s.committed /\ Progress(s.chosen) = s.committed
NoRolloverWitness == ~(s.recovered /\ s.valid /\ s.chosen = 3
  /\ s.manifests = {3} /\ s.generations[1] = 2)
NoLostAckWitness == ~(s.mode = "scan" /\ s.committed = 3 /\ s.next = 3)
=============================================================================
