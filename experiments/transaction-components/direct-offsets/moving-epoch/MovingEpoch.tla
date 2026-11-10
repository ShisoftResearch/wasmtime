----------------------------- MODULE MovingEpoch -----------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, RequireNoPins
ASSUME Fault \in {"None", "ObjectIdMap", "MissingParent", "MissingRam",
 "MissingVolatile", "Scalar", "PartialSeal", "EarlyRetire", "IgnorePins",
 "EarlyResume", "NoAuthority", "PresealRootLP", "EarlySeal", "MissingCarrier",
 "AddressOnly", "RootOnlyPins", "DropCarry"}
(* Finite exclusive relocation. Record 1 is A/v1/value10; current record 2
   is A/v2/value20. Records 2,3 form a cycle. Historical records 1,4 form
   another cycle across chunks. {1,2} share a chunk, so pinning 1 also
   preserves old 2 physically. Destinations 5,6 are copies of 2,3. After
   retirement, slot 3 can be reused by record 7 at a different generation.
   Data writes, data durability, carrier durability and final control seal
   are separate actions. The safe protocol publishes no ordinary root LP.
   A later checkpoint carries provenance after original evidence disappears.
   This is not a compiler, allocator exhaustion, media or concurrency proof. *)
Old == 1..4
New == {5,6}
Identity(p) == IF p \in {1,2,5} THEN "A" ELSE IF p \in {3,6} THEN "B" ELSE "C"
Version(p) == IF p \in {2,5} THEN 2 ELSE 1
Value(p) == IF p = 1 THEN 10 ELSE IF p \in {2,5} THEN 20 ELSE 30
OriginalEdge(p) == CASE p = 1 -> 4 [] p = 4 -> 1 [] p = 2 -> 3 [] OTHER -> 2
OriginalRoots == <<2,3>>
PhysicalMap(p) == IF p = 2 THEN 5 ELSE IF p = 3 THEN 6 ELSE p
PlanMap(p) == IF Fault = "MissingParent" /\ p = 2 THEN 2
              ELSE IF Fault = "ObjectIdMap" /\ p = 1 THEN 5
              ELSE PhysicalMap(p)
MapRoots(r) == <<PlanMap(r[1]), PlanMap(r[2])>>
Source(p) == IF p = 5 THEN 2 ELSE IF p = 6 THEN 3 ELSE p
Edge(p) == IF p \in New THEN PlanMap(OriginalEdge(Source(p))) ELSE OriginalEdge(p)
Targets == {PlanMap(2), PlanMap(3)} \cap New
Chunk(p) == IF p \in {1,2} THEN 10 ELSE IF p \in {3,7} THEN 20 ELSE p * 10
Address(p) == IF p = 7 THEN 3 ELSE p
Generation(p) == IF p = 7 THEN 1 ELSE 0
RECURSIVE Reach(_,_)
Reach(p,n) == IF n = 0 THEN {p} ELSE {p} \cup Reach(Edge(p), n-1)
Proof(p) == [origin |-> p, destination |-> PlanMap(p), version |-> Version(p)]
VARIABLES phase, present, durable, staged, carriersDurable, selected, roots,
 eRoot, ram, volatile, scalar, eActive, authority, installed, running, crashes,
 suffix, proofs, oldEvidence, carried, reused, probe
vars == <<phase, present, durable, staged, carriersDurable, selected, roots,
 eRoot, ram, volatile, scalar, eActive, authority, installed, running, crashes,
 suffix, proofs, oldEvidence, carried, reused, probe>>
Init == /\ phase = "Idle" /\ present = Old /\ durable = Old /\ staged = {}
 /\ carriersDurable = FALSE /\ selected = 0 /\ roots = OriginalRoots /\ eRoot = 1
 /\ ram = OriginalRoots /\ volatile = 3 /\ scalar = 2 /\ eActive = TRUE
 /\ authority = TRUE /\ installed = FALSE /\ running = TRUE /\ crashes = 0
 /\ suffix = <<0,0>> /\ proofs = {} /\ oldEvidence = TRUE /\ carried = FALSE
 /\ reused = FALSE /\ probe = 0
ReleaseE == /\ eActive /\ phase \in {"Idle", "Done"} /\ eActive' = FALSE
 /\ UNCHANGED <<phase, present, durable, staged, carriersDurable, selected, roots,
 eRoot, ram, volatile, scalar, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
Begin == /\ phase = "Idle" /\ (~RequireNoPins \/ ~eActive)
 /\ phase' = "Copy" /\ running' = FALSE
 /\ UNCHANGED <<present, durable, staged, carriersDurable, selected, roots, eRoot,
 ram, volatile, scalar, eActive, authority, installed, crashes, suffix, proofs,
 oldEvidence, carried, reused, probe>>
Copy(p) == /\ phase = "Copy" /\ p \in Targets \ staged
 /\ present' = present \cup {p} /\ staged' = staged \cup {p}
 /\ UNCHANGED <<phase, durable, carriersDurable, selected, roots, eRoot, ram,
 volatile, scalar, eActive, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
Flush(p) == /\ phase \in {"Copy","Prepared"} /\ p \in staged \ durable
 /\ durable' = durable \cup {p}
 /\ UNCHANGED <<phase, present, staged, carriersDurable, selected, roots, eRoot,
 ram, volatile, scalar, eActive, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
Prepare == /\ phase = "Copy" /\ staged = Targets /\ phase' = "Prepared"
 /\ UNCHANGED <<present, durable, staged, carriersDurable, selected, roots,
 eRoot, ram, volatile, scalar, eActive, authority, installed, running, crashes,
 suffix, proofs, oldEvidence, carried, reused, probe>>
FlushCarriers == /\ phase = "Prepared" /\ ~carriersDurable
 /\ carriersDurable' = TRUE
 /\ UNCHANGED <<phase, present, durable, staged, selected, roots, eRoot, ram,
 volatile, scalar, eActive, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
Seal == /\ phase = "Prepared"
 /\ ((Targets \subseteq durable /\ carriersDurable)
      \/ Fault = "EarlySeal" \/ (Fault = "MissingCarrier" /\ Targets \subseteq durable))
 /\ selected' = 1 /\ phase' = "Sealed"
 /\ roots' = (IF Fault = "PartialSeal" THEN <<PlanMap(2),3>> ELSE MapRoots(OriginalRoots))
 /\ eRoot' = (IF eActive THEN PlanMap(eRoot) ELSE eRoot)
 /\ authority' = (Fault # "NoAuthority")
 /\ proofs' = {Proof(p): p \in Old}
 /\ UNCHANGED <<present, durable, staged, carriersDurable, ram, volatile,
 scalar, eActive, installed, running, crashes, suffix, oldEvidence, carried,
 reused, probe>>
Install == /\ phase = "Sealed" /\ phase' = "Installed" /\ installed' = TRUE
 /\ ram' = (IF Fault = "MissingRam" THEN ram ELSE MapRoots(ram))
 /\ volatile' = (IF Fault = "MissingVolatile" THEN volatile ELSE PlanMap(volatile))
 /\ scalar' = (IF Fault = "Scalar" THEN PlanMap(scalar) ELSE scalar)
 /\ UNCHANGED <<present, durable, staged, carriersDurable, selected, roots,
 eRoot, eActive, authority, running, crashes, suffix, proofs, oldEvidence,
 carried, reused, probe>>
Pins == IF eActive THEN Reach(eRoot,Cardinality(Old)) ELSE {}
Retirable == {p \in Old: \A h \in Pins: Chunk(h) # Chunk(p)}
Retire == /\ phase = "Installed" /\ selected = 1 /\ installed /\ phase' = "Retired"
 /\ LET dead == IF Fault = "IgnorePins" THEN Old
                ELSE IF Fault = "RootOnlyPins" /\ eActive
                     THEN {p \in Old: Chunk(p) # Chunk(eRoot)} ELSE Retirable
    IN /\ present' = present \ dead /\ durable' = durable \ dead
 /\ UNCHANGED <<staged, carriersDurable, selected, roots, eRoot, ram, volatile,
 scalar, eActive, authority, installed, running, crashes, suffix, proofs,
 oldEvidence, carried, reused, probe>>
Resume == /\ phase = "Retired" /\ phase' = "Done" /\ running' = TRUE
 /\ UNCHANGED <<present, durable, staged, carriersDurable, selected, roots,
 eRoot, ram, volatile, scalar, eActive, authority, installed, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
Carry == /\ phase \in {"Retired","Done"} /\ ~carried /\ carried' = TRUE
 /\ oldEvidence' = FALSE
 /\ proofs' = (IF Fault = "DropCarry" THEN {} ELSE proofs)
 /\ UNCHANGED <<phase, present, durable, staged, carriersDurable, selected,
 roots, eRoot, ram, volatile, scalar, eActive, authority, installed, running,
 crashes, suffix, reused, probe>>
Reuse == /\ phase \in {"Retired","Done"} /\ ~reused /\ 3 \notin present
 /\ reused' = TRUE /\ present' = present \cup {7} /\ durable' = durable \cup {7}
 /\ UNCHANGED <<phase, staged, carriersDurable, selected, roots, eRoot, ram,
 volatile, scalar, eActive, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, probe>>
Probe == /\ reused /\ probe = 0
 /\ LET matches == {p \in present: Address(p) = Address(3)
          /\ (Fault = "AddressOnly" \/ Generation(p) = Generation(3))}
    IN probe' = (IF matches = {} THEN 0 ELSE CHOOSE p \in matches: TRUE)
 /\ UNCHANGED <<phase, present, durable, staged, carriersDurable, selected,
 roots, eRoot, ram, volatile, scalar, eActive, authority, installed, running,
 crashes, suffix, proofs, oldEvidence, carried, reused>>
Crash == /\ crashes < 2 /\ phase \in {"Copy","Prepared","Sealed","Installed","Retired","Done"}
 /\ phase' = "Recover" /\ crashes' = crashes + 1 /\ running' = FALSE
 /\ present' = durable /\ installed' = FALSE /\ ram' = <<0,0>> /\ volatile' = 0
 /\ UNCHANGED <<durable, staged, carriersDurable, selected, roots, eRoot, scalar,
 eActive, authority, suffix, proofs, oldEvidence, carried, reused, probe>>
Recover == /\ phase = "Recover" /\ authority
 /\ phase' = (IF selected = 0 THEN "Idle" ELSE "Installed")
 /\ ram' = (IF suffix # <<0,0>> THEN suffix ELSE roots)
 /\ volatile' = 0 /\ installed' = (selected = 1)
 /\ staged' = (IF selected = 0 THEN {} ELSE staged)
 /\ running' = (selected = 0)
 /\ UNCHANGED <<present, durable, carriersDurable, selected, roots, eRoot,
 scalar, eActive, authority, crashes, suffix, proofs, oldEvidence, carried,
 reused, probe>>
BadRootLP == /\ Fault = "PresealRootLP" /\ phase = "Prepared"
 /\ suffix' = MapRoots(OriginalRoots)
 /\ UNCHANGED <<phase, present, durable, staged, carriersDurable, selected,
 roots, eRoot, ram, volatile, scalar, eActive, authority, installed, running,
 crashes, proofs, oldEvidence, carried, reused, probe>>
BadEarlyRetire == /\ Fault = "EarlyRetire" /\ phase \in {"Copy","Prepared"}
 /\ present' = present \ Old /\ durable' = durable \ Old
 /\ UNCHANGED <<phase, staged, carriersDurable, selected, roots, eRoot, ram,
 volatile, scalar, eActive, authority, installed, running, crashes, suffix,
 proofs, oldEvidence, carried, reused, probe>>
BadEarlyResume == /\ Fault = "EarlyResume" /\ phase = "Sealed" /\ running' = TRUE
 /\ UNCHANGED <<phase, present, durable, staged, carriersDurable, selected,
 roots, eRoot, ram, volatile, scalar, eActive, authority, installed, crashes,
 suffix, proofs, oldEvidence, carried, reused, probe>>
Done == /\ phase = "Done" /\ UNCHANGED vars
Next == ReleaseE \/ Begin \/ (\E p \in Targets: Copy(p) \/ Flush(p)) \/ Prepare
 \/ FlushCarriers \/ Seal \/ Install \/ Retire \/ Resume \/ Carry \/ Reuse \/ Probe
 \/ Crash \/ Recover \/ BadRootLP \/ BadEarlyRetire \/ BadEarlyResume \/ Done
Spec == Init /\ [][Next]_vars
TypeOK == /\ phase \in {"Idle","Copy","Prepared","Sealed","Installed","Retired","Done","Recover"}
 /\ present \subseteq Old \cup New \cup {7} /\ durable \subseteq present
 /\ staged \subseteq Targets /\ selected \in 0..1 /\ crashes \in 0..2
DurableCohort == roots = IF selected = 0 THEN OriginalRoots ELSE MapRoots(OriginalRoots)
DurablePointers == /\ {roots[1],roots[2]} \subseteq present
 /\ {Edge(roots[1]),Edge(roots[2])} \subseteq present
HistoryPreserved == eActive => /\ eRoot = 1 /\ Reach(eRoot,Cardinality(Old)) \subseteq present
 /\ Value(eRoot) = 10 /\ Version(eRoot) = 1
GraphPreserved == selected = 1 => \A p \in {2,3}:
 /\ Identity(PlanMap(p)) = Identity(p) /\ Version(PlanMap(p)) = Version(p)
 /\ Value(PlanMap(p)) = Value(p) /\ Edge(PlanMap(p)) = PlanMap(OriginalEdge(p))
RootBeforeResume == (running /\ selected = 1) =>
 /\ installed /\ ram = MapRoots(OriginalRoots) /\ volatile \in {0,PlanMap(3)}
ScalarPreserved == scalar = 2
AuthoritySurvives == authority
SuffixAuthorized == (suffix # <<0,0>>) => selected = 1
PublicationDurable == selected = 1 => /\ Targets \subseteq durable /\ carriersDurable
GenerationQualified == reused =>
 /\ Address(7) = Address(3) /\ Generation(7) # Generation(3) /\ probe = 0
CumulativeAuthority == selected = 1 =>
 \A p \in (IF eActive THEN Old ELSE {2,3}): Proof(p) \in proofs
=============================================================================
