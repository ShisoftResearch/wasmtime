------------------------- MODULE NonmovingCheckpoint -------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANT Fault
ASSUME Fault \in {"None", "EarlyRetire", "UnsealedAuthority", "Incomplete", "Move"}
(* Finite GCIP1 authority substitution, not a model of compiler roots, CRC
   collisions, sectors, or concurrent mutators. Addresses name native records;
   the original committed LPs or selected main seal are the only authority.
   Records 1,2 form a cycle; chunk 10 also contains dead record 3. Chunk 20
   contains only dead record 4. Mixed chunks are retained, never evacuated. *)
Live == {1,2}
Native == 1..4
CRC(p) == 100 + p
Witness(p) == [tag |-> "GCIP1", ptr |-> p, gen |-> 0, crc |-> CRC(p)]
Witnesses == {Witness(p): p \in Live}
VARIABLES phase, epoch, staged, selected, ordinary, present, crashes
vars == <<phase, epoch, staged, selected, ordinary, present, crashes>>
Init == /\ phase = "Idle" /\ epoch = 0 /\ staged = {} /\ selected = {}
        /\ ordinary = Native /\ present = Native /\ crashes = 0
Begin == /\ phase = "Idle" /\ epoch < 2 /\ phase' = "Capture" /\ staged' = {}
         /\ UNCHANGED <<epoch, selected, ordinary, present, crashes>>
Stage(p) == /\ phase = "Capture" /\ p \in Live \cap present
            /\ (p \in ordinary \/ Witness(p) \in selected)
            /\ staged' = staged \cup {Witness(p)}
            /\ UNCHANGED <<phase, epoch, selected, ordinary, present, crashes>>
Seal == /\ phase = "Capture"
        /\ (staged = Witnesses \/ Fault = "Incomplete")
        /\ selected' = staged /\ phase' = "Sealed" /\ epoch' = epoch + 1
        /\ UNCHANGED <<ordinary, present, staged, crashes>>
Retire == /\ phase = "Sealed" /\ present' = present \ {4}
          /\ ordinary' = {} /\ phase' = "Idle"
          /\ UNCHANGED <<epoch, selected, staged, crashes>>
Crash == /\ crashes < 2 /\ phase \in {"Capture", "Sealed"}
         /\ phase' = "Idle" /\ staged' = {} /\ crashes' = crashes + 1
         /\ UNCHANGED <<epoch, selected, ordinary, present>>
Bad == \/ /\ Fault = "EarlyRetire" /\ phase = "Capture"
          /\ present' = present \ {1,2,3}
          /\ UNCHANGED <<phase, epoch, staged, selected, ordinary, crashes>>
       \/ /\ Fault = "UnsealedAuthority" /\ phase = "Capture"
          /\ ordinary' = {} /\ selected = {}
          /\ UNCHANGED <<phase, epoch, staged, selected, present, crashes>>
       \/ /\ Fault = "Move" /\ phase = "Sealed"
          /\ present' = {5,6} (* Byte-equal copies do not rewrite roots/fields. *)
          /\ UNCHANGED <<phase, epoch, staged, selected, ordinary, crashes>>
Done == /\ phase = "Idle" /\ epoch = 2 /\ UNCHANGED vars
Next == Begin \/ (\E p \in Live: Stage(p)) \/ Seal \/ Retire \/ Crash \/ Bad \/ Done
Spec == Init /\ [][Next]_vars
TypeOK == /\ phase \in {"Idle", "Capture", "Sealed"} /\ epoch \in 0..2
          /\ crashes \in 0..2 /\ staged \subseteq Witnesses
          /\ selected \subseteq Witnesses /\ ordinary \subseteq Native
          /\ present \subseteq 1..6
PointersResolve == Live \subseteq present
Authority == \A p \in Live: p \in ordinary \/ Witness(p) \in selected
SelectedExact == \A w \in selected: /\ w.tag = "GCIP1" /\ w.gen = 0
                                  /\ w.crc = CRC(w.ptr) /\ w.ptr \in present
=============================================================================
