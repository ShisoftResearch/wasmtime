------------------------- MODULE ForwardChain -------------------------
EXTENDS Naturals, Integers, FiniteSets, TLC
CONSTANTS N, Objects, Fault, Witness, Mode, CrashLimit
Tx == 1..N
Nodes == 0..N
None == -1
Pairs == Tx \X Objects
VARIABLES phase, observed, stageTail, prev, bodies, next, diskNext,
          installed, stamp, watermark, gate, running, crashes, recovered, recoveredAt
vars == <<phase, observed, stageTail, prev, bodies, next, diskNext,
          installed, stamp, watermark, gate, running, crashes, recovered, recoveredAt>>
Max(S) == CHOOSE x \in S : \A y \in S : y <= x
Latest(s) == LET eligible == {t \in Tx : stamp[t] > 0 /\ stamp[t] <= s}
             IN IF eligible = {} THEN 0 ELSE CHOOSE t \in eligible :
                stamp[t] = Max({stamp[u] : u \in eligible})
RECURSIVE Fwd(_, _, _)
Fwd(o, a, k) == IF k = 0 \/ a = None THEN {}
               ELSE IF Fault = "stop-aborted" /\ a # 0 /\ phase[a] = "aborted"
               THEN {a} ELSE {a} \cup Fwd(o, next[o][a], k - 1)
RECURSIVE Back(_, _, _)
Back(o, a, k) == IF k = 0 \/ a = 0 THEN {a}
                ELSE {a} \cup Back(o, prev[a][o], k - 1)
Accessible(o, a) == IF Fault = "no-backward" THEN Fwd(o, a, N + 1)
                    ELSE UNION {Fwd(o, b, N + 1) : b \in Back(o, a, N + 1)}
Read(o, a, s) == LET eligible == {t \in Accessible(o, a) :
                                 t = 0 \/ (stamp[t] > 0 /\ stamp[t] <= s)}
                IN IF eligible = {} THEN None
                   ELSE CHOOSE t \in eligible :
                     \A u \in eligible : stamp[t] >= stamp[u]
Tail(o) == CHOOSE t \in Fwd(o, 0, N + 1) : next[o][t] = None
BodySet(t) == {<<t, o>> : o \in Objects}
Repair(o, p) == LET successors == {t \in Tx : <<t, o>> \in bodies /\ prev[t][o] = p}
                IN IF successors = {} THEN None ELSE CHOOSE t \in successors : TRUE
Init == /\ phase = [t \in Tx |-> "unused"]
        /\ observed = [t \in Tx |-> 0]
        /\ stageTail = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ prev = [t \in Tx |-> [o \in Objects |-> 0]]
        /\ bodies = {} /\ installed = {}
        /\ next = [o \in Objects |-> [n \in Nodes |-> None]]
        /\ diskNext = next
        /\ stamp = [n \in Nodes |-> 0]
        /\ watermark = 0 /\ gate = 0
        /\ running = TRUE /\ crashes = 0 /\ recovered = FALSE /\ recoveredAt = {}
Stage(t) == /\ running /\ Mode = "offset" /\ phase[t] = "unused"
            /\ phase' = [phase EXCEPT ![t] = "staged"]
            /\ observed' = [observed EXCEPT ![t] = Latest(watermark)]
            /\ stageTail' = [stageTail EXCEPT ![t] = [o \in Objects |-> Tail(o)]]
            /\ UNCHANGED <<prev, bodies, next, diskNext, installed, stamp,
                           watermark, gate, running, crashes, recovered, recoveredAt>>
Prepare(t) == /\ running /\ gate = 0 /\ phase[t] = "staged"
              /\ observed[t] = Latest(watermark)
              /\ gate' = t /\ phase' = [phase EXCEPT ![t] = "prepared"]
              /\ prev' = [prev EXCEPT ![t] =
                   IF Fault = "fork" THEN stageTail[t] ELSE [o \in Objects |-> Tail(o)]]
              /\ UNCHANGED <<observed, stageTail, bodies, next, diskNext,
                             installed, stamp, watermark, running, crashes, recovered, recoveredAt>>
Reject(t) == /\ running /\ gate = 0 /\ phase[t] = "staged"
             /\ observed[t] # Latest(watermark)
             /\ phase' = [phase EXCEPT ![t] = "rejected"]
             /\ UNCHANGED <<observed, stageTail, prev, bodies, next, diskNext,
                            installed, stamp, watermark, gate, running, crashes, recovered, recoveredAt>>
PersistBody(t, o) ==
    /\ running /\ gate = t /\ phase[t] = "prepared" /\ <<t, o>> \notin bodies
    /\ bodies' = bodies \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, stageTail, prev, next, diskNext, installed,
                   stamp, watermark, gate, running, crashes, recovered, recoveredAt>>
Install(t, o) ==
    /\ running /\ gate = t /\ phase[t] = "prepared"
    /\ <<t, o>> \in bodies /\ <<t, o>> \notin installed
    /\ next' = [next EXCEPT ![o][prev[t][o]] = t]
    /\ installed' = installed \cup {<<t, o>>}
    /\ UNCHANGED <<phase, observed, stageTail, prev, bodies, diskNext,
                   stamp, watermark, gate, running, crashes, recovered, recoveredAt>>
FlushCell(o, n) ==
    /\ running /\ diskNext[o][n] # next[o][n]
    /\ diskNext' = [diskNext EXCEPT ![o][n] = next[o][n]]
    /\ UNCHANGED <<phase, observed, stageTail, prev, bodies, next, installed,
                   stamp, watermark, gate, running, crashes, recovered, recoveredAt>>
Seal(t) ==
    /\ running /\ gate = t /\ phase[t] = "prepared"
    /\ IF Fault = "early-seal" THEN installed \cap BodySet(t) # {}
       ELSE BodySet(t) \subseteq installed
    /\ phase' = [phase EXCEPT ![t] = "sealed"]
    \* Durable shared decision: stamp is NOT the object version.
    /\ stamp' = [stamp EXCEPT ![t] = watermark + 1]
    /\ UNCHANGED <<observed, stageTail, prev, bodies, next, diskNext, installed,
                   watermark, gate, running, crashes, recovered, recoveredAt>>
Publish(t) ==
    /\ running /\ gate = t /\ phase[t] = "sealed"
    /\ phase' = [phase EXCEPT ![t] = "done"]
    /\ watermark' = stamp[t] /\ gate' = 0
    /\ UNCHANGED <<observed, stageTail, prev, bodies, next, diskNext, installed,
                   stamp, running, crashes, recovered, recoveredAt>>
Abort(t) ==
    /\ running /\ gate = t /\ phase[t] = "prepared"
    /\ (Fault = "early-abort" \/ BodySet(t) \subseteq installed)
    /\ phase' = [phase EXCEPT ![t] = "aborted"] /\ gate' = 0
    /\ UNCHANGED <<observed, stageTail, prev, bodies, next, diskNext, installed,
                   stamp, watermark, running, crashes, recovered, recoveredAt>>
Crash ==
    /\ running /\ crashes < CrashLimit /\ Mode = "offset"
    /\ running' = FALSE /\ crashes' = crashes + 1
    /\ next' = [o \in Objects |-> [n \in Nodes |-> None]]
    /\ installed' = {} /\ gate' = 0
    /\ UNCHANGED <<phase, observed, stageTail, prev, bodies, diskNext,
                   stamp, watermark, recovered, recoveredAt>>
Recover ==
    /\ ~running
    /\ next' = IF Fault = "trust-cells" THEN diskNext
                ELSE [o \in Objects |-> [n \in Nodes |-> Repair(o, n)]]
    /\ installed' = bodies
    /\ phase' = [t \in Tx |-> IF stamp[t] > 0 THEN "done"
                   ELSE IF phase[t] = "unused" THEN "unused" ELSE "aborted"]
    /\ watermark' = Max({stamp[n] : n \in Nodes})
    /\ running' = TRUE /\ recovered' = TRUE
    /\ recoveredAt' = recoveredAt \cup {Max({stamp[n] : n \in Nodes})}
    /\ UNCHANGED <<observed, stageTail, prev, bodies, diskNext, stamp, gate, crashes>>
Next == \/ \E t \in Tx : Stage(t) \/ Prepare(t) \/ Reject(t) \/ Seal(t) \/ Publish(t) \/ Abort(t)
        \/ \E t \in Tx, o \in Objects : PersistBody(t, o) \/ Install(t, o)
        \/ \E o \in Objects, n \in Nodes : FlushCell(o, n)
        \/ Crash \/ Recover
        \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
TypeOK == /\ bodies \subseteq Pairs /\ installed \subseteq bodies
          /\ next \in [Objects -> [Nodes -> Nodes \cup {None}]]
          /\ diskNext \in [Objects -> [Nodes -> Nodes \cup {None}]]
          /\ prev \in [Tx -> [Objects -> Nodes]]
          /\ crashes \in 0..CrashLimit /\ recoveredAt \subseteq 0..N
          /\ stamp \in [Nodes -> 0..N] /\ watermark \in 0..N /\ gate \in Nodes
NoFork == \A o \in Objects, p \in Nodes :
            Cardinality({t \in Tx : <<t, o>> \in bodies /\ prev[t][o] = p}) <= 1
Ancestry == \A t \in Tx, o \in Objects : <<t, o>> \in bodies =>
              prev[t][o] # t /\ (prev[t][o] = 0 \/ <<prev[t][o], o>> \in bodies)
DurableClosure == \A t \in Tx : stamp[t] > 0 => BodySet(t) \subseteq bodies
AtomicPair == running => \A a, b \in Objects : Read(a, 0, watermark) = Read(b, 0, watermark)
ReadAgreement == running => \A o \in Objects : \A a \in Fwd(o, 0, N + 1), s \in 0..watermark :
                              Read(o, a, s) = Latest(s)
NoTableChain == Mode = "table" => bodies = {} /\ installed = {} /\
               next = [o \in Objects |-> [n \in Nodes |-> None]] /\ watermark = 0
ReadNew == running /\ watermark >= 1 /\ \A o \in Objects : Read(o, 0, watermark) # 0
ReadOld == ReadNew /\ \A o \in Objects : Read(o, Latest(watermark), 0) = 0
AbortedMiddle == running /\ \E a, b \in Tx : a # b /\ phase[a] = "aborted" /\
                 stamp[b] > 0 /\ \A o \in Objects : prev[b][o] = a /\ Read(o, 0, watermark) = b
ThreeVersions == N >= 3 /\ running /\ \E a, b, c \in Tx :
                 a # b /\ b # c /\ a # c /\ stamp[a] > 0 /\ phase[b] = "aborted" /\
                 stamp[c] > stamp[a] /\ \A o \in Objects : prev[b][o] = a /\ prev[c][o] = b
RecoveryAlias == recovered /\ ReadNew
RecoveryWithoutFlush == RecoveryAlias /\ diskNext = [o \in Objects |-> [n \in Nodes |-> None]]
Conflict == \E t \in Tx : phase[t] = "rejected"
TwoCommits == watermark = 2
RecoveryTwice == running /\ {1, 2} \subseteq recoveredAt /\ ReadNew
TableEmpty == Mode = "table" /\ NoTableChain
Target == CASE Witness = "read-new" -> ReadNew
            [] Witness = "read-old" -> ReadOld
            [] Witness = "abort-middle" -> AbortedMiddle
            [] Witness = "three-versions" -> ThreeVersions
            [] Witness = "recovery-alias" -> RecoveryAlias
            [] Witness = "recovery-no-flush" -> RecoveryWithoutFlush
            [] Witness = "conflict" -> Conflict
            [] Witness = "two-commits" -> TwoCommits
            [] Witness = "two-recoveries" -> RecoveryTwice
            [] Witness = "table-empty" -> TableEmpty
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
