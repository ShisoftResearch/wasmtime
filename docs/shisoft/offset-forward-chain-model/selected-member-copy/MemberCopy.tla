--------------------------- MODULE MemberCopy ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Fault, Witness
Roles == {"E", "F"}
Nodes == 1..8
At(c,r) == CASE c = 1 -> IF r = "E" THEN 1 ELSE 2
               [] c = 2 -> IF r = "E" THEN 4 ELSE 5
               [] OTHER -> IF r = "E" THEN 6 ELSE 7
Pair(c) == {At(c,r) : r \in Roles}
Semantic(n) == CASE n \in {1,4,6} -> <<10,11,1>>
    [] n \in {2,5,7} -> <<30,33,3>> [] n = 3 -> <<99,22,2>> [] OTHER -> <<77,11,1>>
\* Semantic tuple = own payload, original publication key, original timestamp.
Cert(n) == [raw |-> n, gen |-> 0, semantic |-> Semantic(n), committed |-> n # 3]
VARIABLE x
vars == <<x>>
Init == x = [selected |-> 1, control |-> 1, carried |-> FALSE, controls |-> {1}, live |-> {1,2,3,8},
    gen |-> [n \in Nodes |-> 0], data |-> [n \in Nodes |-> Semantic(n)],
    certs |-> {Cert(1),Cert(2),Cert(3)}, plans |-> {}, copied |-> {},
    lp |-> TRUE, retired |-> {}, running |-> TRUE, crashes |-> 0,
    recoveredAt |-> {}, reused |-> FALSE]
DropLP == /\ x.running /\ x.lp /\ x' = [x EXCEPT !.lp = FALSE]
Source(r) == CASE Fault = "aborted-copy" /\ r = "E" -> 3
    [] Fault = "key-is-proof" /\ r = "E" -> 8
    [] Fault = "E-to-current" /\ r = "F" -> At(x.selected,"E")
    [] Fault = "stale-control" /\ x.selected = 2 /\ r = "E" -> 1
    [] OTHER -> At(x.selected,r)
Proof(r) == CASE Fault = "key-is-proof" /\ r = "E" -> Cert(At(x.selected,"E"))
    [] Fault = "stale-control" /\ x.selected = 2 /\ r = "E" -> Cert(1)
    [] OTHER -> Cert(Source(r))
Plan(r) == /\ x.running /\ ~x.lp /\ x.selected < 3
    /\ (x.selected = 1 \/ 1 \in x.retired)
    /\ ~(\E p \in x.plans : p.role = r)
    /\ x' = [x EXCEPT !.plans = @ \cup {
        [role |-> r, source |-> Source(r), destination |-> At(x.selected+1,r),
         parent |-> IF Fault = "stale-control" /\ x.selected = 2 THEN 1 ELSE x.control,
         member |-> Proof(r), kind |-> IF Fault = "fake-ordinary" THEN "ordinary" ELSE "member"]}]
Persist(p) == /\ x.running /\ p \in x.plans /\ p.destination \notin x.copied
    /\ x' = [x EXCEPT !.live = @ \cup {p.destination}, !.copied = @ \cup {p.destination},
        !.data[p.destination] = IF Fault = "change-payload" THEN <<88,11,1>> ELSE x.data[p.source]]
Seal == /\ x.running /\ Cardinality(x.plans) = 2
    /\ (Pair(x.selected+1) \subseteq x.copied \/ Fault = "seal-before-body")
    /\ x' = [x EXCEPT !.selected = @+1, !.control = @+1, !.controls = @ \cup {x.control+1},
       !.certs = IF Fault = "omit-E-member" THEN {Cert(At(x.selected+1,"F"))}
                 ELSE {Cert(n) : n \in Pair(x.selected+1)}, !.plans = {}, !.copied = {}]
Retire == /\ x.running
    /\ ((x.selected > 1 /\ x.selected-1 \notin x.retired) \/ (Fault = "retire-before-seal" /\ x.selected = 1))
    /\ LET old == IF x.selected = 1 THEN 1 ELSE x.selected-1 IN
       x' = [x EXCEPT !.live = @ \ Pair(old), !.controls = IF x.selected = 1 THEN {} ELSE {x.control}, !.retired = @ \cup {old}]
Carry == /\ x.running /\ x.selected = 2 /\ 1 \in x.retired /\ ~x.carried
    /\ x.plans = {}
    /\ x' = [x EXCEPT !.control = @+1, !.controls = @ \cup {x.control+1}, !.carried = TRUE]
ForgetControls == /\ x.running /\ Cardinality(x.controls) > 1
    /\ x' = [x EXCEPT !.controls = {x.control}]
ReuseOld == /\ x.running /\ 1 \in x.retired /\ ~x.reused
    /\ LET old == IF Fault = "reuse-selected" THEN At(x.selected,"E") ELSE 1 IN
       x' = [x EXCEPT !.live = @ \cup {old}, !.gen[old] = 1, !.data[old] = <<77,77,7>>, !.reused = TRUE]
Crash == /\ x.running /\ x.crashes < 2
    /\ x' = [x EXCEPT !.running = FALSE, !.crashes = @+1, !.plans = {}, !.copied = {}]
Recover == /\ ~x.running /\ x' = [x EXCEPT !.running = TRUE, !.recoveredAt = @ \cup {x.selected}]
Next == DropLP \/ (\E r \in Roles : Plan(r)) \/ (\E p \in x.plans : Persist(p)) \/
    Seal \/ Retire \/ Carry \/ ForgetControls \/ ReuseOld \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
ExactSource == \A p \in x.plans : /\ p.member \in x.certs /\ p.parent = x.control
    /\ p.member.raw = p.source /\ p.source \in x.live /\ p.member.gen = x.gen[p.source]
    /\ p.member.semantic = x.data[p.source]
CommittedCopyOnly == \A p \in x.plans : p.member.committed
NoFakeOrdinary == \A p \in x.plans : p.kind = "member"
RoleAuthority == \A p \in x.plans : p.source = At(x.selected,p.role)
CopySemantics == \A p \in x.plans : p.destination \in x.copied => x.data[p.destination] = p.member.semantic
SelectedClosure == /\ x.control \in x.controls
    /\ \A r \in Roles : \E m \in x.certs : /\ m.raw = At(x.selected,r) /\ m.committed
        /\ m.raw \in x.live /\ m.gen = x.gen[m.raw]
        /\ m.semantic = x.data[m.raw] /\ m.semantic = Semantic(At(1,r))
Target == CASE Witness = "E-copy-without-LP" -> ~x.lp /\ x.selected = 2 /\ SelectedClosure
    [] Witness = "retire-recover" -> 1 \in x.retired /\ 2 \in x.recoveredAt /\ x.running
    [] Witness = "copy-twice-retire-recover" -> {1,2} \subseteq x.retired /\ 3 \in x.recoveredAt /\ x.running
    [] Witness = "two-recoveries" -> {1,2} \subseteq x.retired /\ {2,3} \subseteq x.recoveredAt /\ x.running
    [] Witness = "reuse-original" -> x.reused /\ 3 \in x.recoveredAt /\ x.running
    [] Witness = "carry-copy-recover" -> x.carried /\ x.control = 4 /\ x.controls = {4}
         /\ {1,2} \subseteq x.retired /\ 3 \in x.recoveredAt /\ x.running
    [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
