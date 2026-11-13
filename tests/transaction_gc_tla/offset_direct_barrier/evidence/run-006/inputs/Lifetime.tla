----------------------------- MODULE Lifetime -----------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Fault, Trace, TargetDomain
VARIABLE s
vars == <<s>>
Objects == 1..2
Readers == 1..2
Domains == {"root", "heap", "host", "workspace", "stack", "E"}
Active == {r \in Readers : s.pc[r] # "idle"}
Dest(o) == o + 2
Old(p) == p \in Objects
Identity(p) == IF p \in Objects THEN
                 IF s.old = "reused" THEN 3 - p ELSE p
              ELSE p - 2
Live(p) == IF Old(p) THEN s.old # "free" ELSE s.copies
NewRefs(d) == [o \in Objects |-> IF d = "E" /\ ~Trace THEN 0 ELSE Dest(o)]
Init == s = [gate |-> TRUE, phase |-> "idle", started |-> FALSE,
    copies |-> FALSE, copiesDurable |-> FALSE, bundle |-> FALSE,
    selected |-> FALSE, installed |-> FALSE, old |-> "live",
    refs |-> [d \in Domains |-> [o \in Objects |-> IF d = "E" /\ ~Trace THEN 0 ELSE o]],
    pc |-> [r \in Readers |-> "idle"], ptr |-> [r \in Readers |-> 0],
    map |-> 1, enteredMap |-> [r \in Readers |-> 1], reads |-> [r \in Readers |-> 0],
    boundary |-> [r \in Readers |-> FALSE], afterReuse |-> [r \in Readers |-> FALSE],
    chosen |-> [r \in Readers |-> "root"], futureDomains |-> {},
    crash |-> FALSE, recovered |-> FALSE, memorySafe |-> TRUE,
    mappingSafe |-> TRUE, identitySafe |-> TRUE, resolvable |-> TRUE,
    futureDone |-> FALSE, twoReaders |-> FALSE, boundaryDone |-> FALSE,
    recoveredRead |-> FALSE, eRead |-> FALSE, drained |-> FALSE]
Enter(r, d) == /\ s.gate /\ s.pc[r] = "idle" /\ s.reads[r] < 2
    /\ s.refs[d][r] # 0
    /\ s' = [s EXCEPT !.pc[r] = "address", !.ptr[r] = s.refs[d][r],
        !.enteredMap[r] = s.map, !.boundary[r] = FALSE,
        !.afterReuse[r] = s.old = "reused",
        !.chosen[r] = d,
        !.twoReaders = @ \/ Cardinality(Active) = 1,
        !.eRead = @ \/ d = "E"]
Load(r) == /\ s.pc[r] = "address"
    /\ LET p == s.ptr[r]
           generationOK == ~(Old(p) /\ s.old = "reused") \/ Fault = "WrapABA"
       IN s' = [s EXCEPT !.pc[r] = "loaded",
           !.memorySafe = @ /\ Live(p),
           !.mappingSafe = @ /\ s.enteredMap[r] = s.map,
           !.resolvable = @ /\ generationOK,
           !.identitySafe = @ /\ (~generationOK \/ Identity(p) = r),
           !.futureDone = @ \/ (s.afterReuse[r] /\ Live(p) /\ generationOK /\ Identity(p) = r),
           !.futureDomains = IF s.afterReuse[r] /\ Live(p) /\ generationOK /\ Identity(p) = r
                            THEN @ \cup {s.chosen[r]} ELSE @,
           !.recoveredRead = @ \/ (s.recovered /\ Live(p) /\ generationOK /\ Identity(p) = r)]
Exit(r) == /\ s.pc[r] = "loaded"
    /\ s' = [s EXCEPT !.pc[r] = "idle", !.ptr[r] = 0, !.reads[r] = @ + 1]
(* Boundaries invalidate the native pointer before releasing the registration.
   A later Enter obtains a newly bound address from a registered raw root. *)
Handoff(r) == /\ s.pc[r] = "address" /\ ~s.boundary[r]
    /\ s' = [s EXCEPT !.pc[r] = "idle",
        !.ptr[r] = IF Fault = "KeepPointer" THEN @ ELSE 0,
        !.boundary[r] = TRUE, !.boundaryDone = TRUE]
StalePointer(r) == /\ Fault = "KeepPointer" /\ s.boundary[r] /\ s.pc[r] = "idle"
    /\ s.old = "reused"
    /\ s' = [s EXCEPT !.pc[r] = "address"]
Close == /\ s.phase = "idle" /\ ~s.started
    /\ s' = [s EXCEPT !.gate = FALSE, !.phase = "drain", !.started = TRUE]
Drain == /\ s.phase = "drain" /\ (Active = {} \/ Fault = "IgnoreEpoch")
    /\ s' = [s EXCEPT !.phase = "copy", !.drained = Active = {}]
Copy == /\ s.phase = "copy"
    /\ s' = [s EXCEPT !.phase = "flush", !.copies = TRUE]
Flush == /\ s.phase = "flush"
    /\ s' = [s EXCEPT !.phase = "bundle", !.copiesDurable = TRUE]
PrepareBundle == /\ s.phase = "bundle"
    /\ s' = [s EXCEPT !.phase = "select", !.bundle = TRUE]
Select == /\ s.phase = "select" /\ s.bundle /\ s.copiesDurable
    /\ s' = [s EXCEPT !.phase = "install", !.selected = TRUE]
Install == /\ s.phase = "install"
    /\ s' = [s EXCEPT !.phase = "retire", !.installed = TRUE,
        !.refs = [d \in Domains |->
            IF Fault = "Skip_" \o d \/ Fault \in {"EpochOnly", "WrapABA"}
            THEN s.refs[d] ELSE NewRefs(d)]]
Retire == /\ s.phase = "retire" /\ s.selected /\ s.installed
    /\ s' = [s EXCEPT !.phase = "reuse", !.old = "free"]
Reuse == /\ s.phase = "reuse"
    /\ s' = [s EXCEPT !.phase = "open", !.old = "reused"]
Open == /\ s.phase = "open"
    /\ s' = [s EXCEPT !.phase = "done", !.gate = TRUE]
(* Fault controls model unsafe retirement or native alias replacement without
   the required continuous exclusion; audit flags never enable these actions. *)
EarlyRetire == /\ Fault = "RetireBeforeSeal" /\ s.phase = "select"
    /\ s' = [s EXCEPT !.old = "reused"]
Remap == /\ Fault = "WriterBase" /\ s.map = 1 /\ Active # {}
    /\ s' = [s EXCEPT !.map = 2]
Crash == /\ ~s.crash /\ s.phase # "recover"
    /\ s' = [s EXCEPT !.crash = TRUE, !.gate = FALSE, !.phase = "recover",
        !.copies = s.copiesDurable,
        !.pc = [r \in Readers |-> "idle"], !.ptr = [r \in Readers |-> 0],
        !.reads = [r \in Readers |-> 0], !.boundary = [r \in Readers |-> FALSE],
        !.refs = [d \in Domains |-> [o \in Objects |-> 0]]]
Recover == /\ s.phase = "recover"
    /\ s' = [s EXCEPT !.phase = "done", !.recovered = TRUE, !.gate = TRUE,
        !.refs = [d \in Domains |-> [o \in Objects |->
            IF d \in {"host", "workspace", "stack"} \/ (d = "E" /\ ~Trace) THEN 0
            ELSE IF s.selected /\ ~(Fault = "RecoveryOldRoot" /\ d = "root")
                 THEN Dest(o) ELSE o]]]
Actions == (\E r \in Readers, d \in Domains : Enter(r, d))
    \/ (\E r \in Readers : Load(r) \/ Exit(r) \/ Handoff(r) \/ StalePointer(r))
    \/ Close \/ Drain \/ Copy \/ Flush \/ PrepareBundle \/ Select \/ Install
    \/ Retire \/ Reuse \/ Open \/ EarlyRetire \/ Remap \/ Crash \/ Recover
Spec == Init /\ [][Actions]_vars
TypeOK == /\ s.old \in {"live", "free", "reused"}
    /\ s.pc \in [Readers -> {"idle", "address", "loaded"}]
    /\ s.ptr \in [Readers -> 0..4]
    /\ s.reads \in [Readers -> 0..2]
    /\ s.refs \in [Domains -> [Objects -> 0..4]]
    /\ s.map \in 1..2 /\ s.enteredMap \in [Readers -> 1..2]
    /\ s.chosen \in [Readers -> Domains] /\ s.futureDomains \subseteq Domains
ReadMemorySafe == s.memorySafe
StableActiveMapping == s.mappingSafe
FutureReferenceResolves == s.resolvable
IdentityCorrect == s.identitySafe
NoFutureWitness == ~s.futureDone
NoRecoveryWitness == ~(s.recoveredRead /\ s.old = "reused")
NoTwoReadersWitness == ~s.twoReaders
NoBoundaryWitness == ~(s.boundaryDone /\ s.futureDone)
NoDomainWitness == TargetDomain \notin s.futureDomains
=============================================================================
