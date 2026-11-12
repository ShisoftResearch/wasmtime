------------------------- MODULE ChainCheckpoint -------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, Witness
Nodes == 1..6
Base == {1,2,3,4}
Current == {1,2,3,5}
TruthCommitted == {1,3,4,5}
Prev == [n \in Nodes |-> CASE n = 2 -> 1 [] n = 3 -> 2 [] n = 5 -> 3 [] OTHER -> 0]
Stamp == [n \in Nodes |-> CASE n = 4 -> 1 [] n = 6 -> 3 [] OTHER -> n]
Key == [n \in Nodes |-> IF n = 6 THEN 3 ELSE n]
Member(n) == [raw |-> n, generation |-> 0, prev |-> Prev[n],
              stamp |-> Stamp[n], key |-> Key[n],
              committed |-> n \in TruthCommitted, current |-> n \in Current]
Raw(S) == {m.raw : m \in S}
VARIABLE x
vars == <<x>>
Init == x = [bodies |-> Base \cup {6}, gen |-> [n \in Nodes |-> 0],
    native |-> Base, selected |-> {}, captured |-> {}, cut |-> {},
    phase |-> "idle", round |-> 0, retired |-> 0,
    running |-> TRUE, crashes |-> 0, recoveries |-> 0, recoveredAt |-> {},
    installed |-> {Member(n) : n \in Base}, appended |-> FALSE,
    appendedDuringCapture |-> FALSE, appendedAfterRetirement |-> FALSE,
    reused |-> FALSE, read |-> FALSE]
Needed == x.bodies \ {6}
NativeMembers == {Member(n) : n \in x.native}
Evidence == x.selected \cup NativeMembers
BuildInput == Evidence
CaptureSet == CASE Fault = "omit-aborted" -> {m \in BuildInput : m.raw # 2}
    [] Fault = "winners-only" -> {m \in BuildInput : m.raw \notin {1,2}}
    [] Fault = "omit-E" -> {m \in BuildInput : m.raw # 4}
    [] Fault = "abort-is-commit" -> {[m EXCEPT !.committed = TRUE] : m \in BuildInput}
    [] Fault = "E-is-current" -> {[m EXCEPT !.current = TRUE] : m \in BuildInput}
    [] Fault = "key-is-proof" -> BuildInput \cup {[Member(6) EXCEPT !.committed = TRUE]}
    [] OTHER -> BuildInput
Append == /\ x.running /\ ~x.appended
    /\ x' = [x EXCEPT !.bodies = @ \cup {5}, !.native = @ \cup {5},
          !.installed = @ \cup {Member(5)}, !.appended = TRUE,
          !.appendedDuringCapture = (x.phase = "captured"),
          !.appendedAfterRetirement = (x.retired > 0)]
Capture == /\ x.running /\ x.phase = "idle" /\ x.round < 2
    /\ x' = [x EXCEPT !.captured = CaptureSet, !.cut = Needed,
                     !.phase = "captured", !.round = @ + 1]
Seal == /\ x.running /\ x.phase = "captured"
    /\ x' = [x EXCEPT !.selected = x.captured, !.phase = "sealed"]
Retire == /\ x.running /\ (x.phase = "sealed" \/ (Fault = "early-retire" /\ x.phase = "captured"))
    /\ x' = [x EXCEPT !.native = IF Fault = "retire-suffix" THEN {} ELSE @ \ x.cut,
                     !.phase = "idle", !.retired = @ + 1]
Reuse == /\ x.running /\ ~x.reused /\ x.retired > 0
    /\ x' = [x EXCEPT !.gen[IF Fault = "reuse-selected" THEN 2 ELSE 6] = 1,
                     !.reused = TRUE]
Crash == /\ x.running /\ x.crashes < 2
    /\ x' = [x EXCEPT !.running = FALSE, !.crashes = @ + 1,
                     !.installed = {}, !.captured = {}, !.cut = {}, !.phase = "idle"]
Recover == /\ ~x.running
    /\ x' = [x EXCEPT !.running = TRUE, !.recoveries = @ + 1, !.recoveredAt = @ \cup {x.retired}, !.installed = Evidence]
Read == /\ x.running /\ x.recoveries > 0 /\ ~x.read
    /\ x' = [x EXCEPT !.read = TRUE]
Next == Append \/ Capture \/ Seal \/ Retire \/ Reuse \/ Crash \/ Recover \/ Read
Spec == Init /\ [][Next]_vars
Bound(m) == m.raw \in x.bodies /\ m.generation = x.gen[m.raw]
    /\ m.prev = Prev[m.raw] /\ m.stamp = Stamp[m.raw] /\ m.key = Key[m.raw]
AuthorityCoverage == Needed \subseteq Raw(Evidence)
OutcomeSound == \A m \in Evidence : m.committed = (m.raw \in TruthCommitted)
RoleSound == \A m \in Evidence : m.current = (m.raw \in Current)
SourceBound == \A m \in Evidence : Bound(m)
TopologyClosed == \A m \in Evidence : m.current /\ m.prev # 0 =>
    \E p \in Evidence : p.raw = m.prev /\ p.current
RECURSIVE Walk(_, _, _)
Walk(S, a, fuel) == IF fuel = 0 \/ a \notin Raw(S) THEN {}
    ELSE {a} \cup UNION {Walk(S, m.raw, fuel-1) : m \in {n \in S : n.current /\ n.prev = a}}
LiveInstalled == {m \in x.installed : m.current}
VisibleFrom(a) == {m.raw : m \in {n \in LiveInstalled : n.committed /\ n.raw \in Walk(LiveInstalled,a,6)}}
Latest(a) == IF VisibleFrom(a) = {} THEN 0 ELSE CHOOSE n \in VisibleFrom(a) :
    \A k \in VisibleFrom(a) : Stamp[n] >= Stamp[k]
RebuiltReads == x.running => /\ Latest(1) = (IF x.appended THEN 5 ELSE 3)
    /\ Latest(2) = (IF x.appended THEN 5 ELSE 3)
    /\ \E e \in x.installed : e.raw = 4 /\ e.committed /\ ~e.current /\ e.stamp = 1
    /\ \A m \in x.installed : Bound(m)
Target == CASE Witness = "abort-route-recover" -> x.read /\ x.retired > 0 /\ 2 \in Raw(x.installed)
    [] Witness = "interleaved-suffix" -> x.read /\ x.retired > 0 /\ x.appendedDuringCapture /\ Latest(1) = 5
    [] Witness = "append-after-retire" -> x.read /\ x.appendedAfterRetirement /\ Latest(2) = 5
    [] Witness = "two-seals-two-recoveries" -> x.read /\ x.retired = 2 /\ x.recoveries = 2 /\ {1,2} \subseteq x.recoveredAt
    [] Witness = "reuse-unselected" -> x.read /\ x.retired > 0 /\ x.reused /\ 6 \notin Raw(x.installed)
    [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
