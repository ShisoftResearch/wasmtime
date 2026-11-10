--------------------------- MODULE OffsetInterleave ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
(* One Store, one captured E, at most two application commits and two crashes.
   Each commit writes a complete new physical cohort with new record versions.
   IDs 1 and 2 are initially reachable, 3 is garbage, 4 is published after E.
   A staged write has no authority until its application commit. *)
Ids == 1..4
Gens == 0..2
Base == 1..3
Records(g, ids) == {<<g,i>> : i \in ids}
Objects(g) == IF g = 0 THEN Base ELSE Ids
VARIABLES phase, gen, choice, staged, physical, rootGen, edgeGen,
          seen, scanned, savedSeen, savedScanned, keep, sealed, crashes, commits,
          event
vars == <<phase, gen, choice, staged, physical, rootGen, edgeGen,
          seen, scanned, savedSeen, savedScanned, keep, sealed, crashes, commits,
          event>>
Root(c) == IF c = 2 THEN 4 ELSE 1
Edges(c,i) == CASE i = 1 -> IF c = 1 THEN {4} ELSE {2}
                [] i = 2 -> {1}
                [] i = 4 -> {2}
                [] OTHER -> {}
Expand(c,s) == s \cup UNION {Edges(c,i) : i \in s}
(* Independent F oracle. Four expansions suffice for this finite graph. *)
Reach(c) == Expand(c, Expand(c, Expand(c, Expand(c,{Root(c)}))))
PostE == {i \in Objects(gen) : i \notin Base \/ gen # 0}
Init == /\ phase = "Trace" /\ gen = 0 /\ choice = 0 /\ staged = 0
        /\ physical = Records(0,Base) /\ rootGen = 0 /\ edgeGen = 0
        /\ seen = {1} /\ scanned = {} /\ savedSeen = seen /\ savedScanned = scanned
        /\ keep = {} /\ sealed = FALSE /\ crashes = 0 /\ commits = 0
        /\ event = "captureE"
Stage(c) == /\ phase = "Trace" /\ staged = 0 /\ gen < 2
            /\ staged' = c /\ event' = "stage"
            /\ rootGen' = (IF Fault = "EarlyRoot" THEN gen+1 ELSE rootGen)
            /\ UNCHANGED <<phase,gen,choice,physical,edgeGen,seen,scanned,
                           savedSeen,savedScanned,keep,sealed,crashes,commits>>
Abort == /\ staged # 0 /\ staged' = 0 /\ event' = "abort"
         /\ UNCHANGED <<phase,gen,choice,physical,rootGen,edgeGen,seen,scanned,
                        savedSeen,savedScanned,keep,sealed,crashes,commits>>
Commit == /\ phase = "Trace" /\ staged # 0 /\ gen < 2
          /\ gen' = gen+1 /\ commits' = commits+1 /\ choice' = staged /\ staged' = 0
          /\ rootGen' = gen' /\ edgeGen' = (IF Fault = "OldEdge" THEN gen ELSE gen')
          /\ physical' = physical \cup Records(gen',Ids)
          /\ event' = "commit"
          /\ UNCHANGED <<phase,seen,scanned,savedSeen,savedScanned,keep,sealed,crashes>>
Mark(i) == /\ phase = "Trace" /\ staged = 0 /\ i \in seen \ scanned
           /\ <<0,i>> \in physical
           /\ seen' = seen \cup Edges((IF Fault = "ReadCurrent" THEN choice ELSE 0),i) /\ scanned' = scanned \cup {i}
           /\ event' = "mark"
           /\ UNCHANGED <<phase,gen,choice,staged,physical,rootGen,edgeGen,
                          savedSeen,savedScanned,keep,sealed,crashes,commits>>
Checkpoint == /\ phase = "Trace" /\ staged = 0 /\ scanned # savedScanned
              /\ savedSeen' = seen /\ savedScanned' = scanned /\ event' = "checkpoint"
              /\ UNCHANGED <<phase,gen,choice,staged,physical,rootGen,edgeGen,
                             seen,scanned,keep,sealed,crashes,commits>>
Close == /\ phase = "Trace" /\ staged = 0 /\ seen = scanned
         /\ phase' = "Closing" /\ event' = "close"
         /\ UNCHANGED <<gen,choice,staged,physical,rootGen,edgeGen,seen,scanned,
                        savedSeen,savedScanned,keep,sealed,crashes,commits>>
Seal == /\ phase = "Closing"
        /\ keep' = (IF Fault = "DropPostE" THEN seen ELSE seen \cup PostE)
        /\ sealed' = TRUE /\ phase' = "Sealed" /\ event' = "sealF"
        /\ UNCHANGED <<gen,choice,staged,physical,rootGen,edgeGen,seen,scanned,
                       savedSeen,savedScanned,crashes,commits>>
Retire == /\ phase = "Sealed" /\ sealed
          /\ physical' = Records(gen,keep) /\ phase' = "Done" /\ event' = "retire"
          /\ UNCHANGED <<gen,choice,staged,rootGen,edgeGen,seen,scanned,
                         savedSeen,savedScanned,keep,sealed,crashes,commits>>
EarlyRetire == /\ Fault = "EarlyRetire" /\ ~sealed /\ gen > 0
               /\ physical' = physical \ Records(0,Base) /\ event' = "earlyRetire"
               /\ UNCHANGED <<phase,gen,choice,staged,rootGen,edgeGen,seen,scanned,
                              savedSeen,savedScanned,keep,sealed,crashes,commits>>
Crash == /\ crashes < 2 /\ phase # "Recovery"
         /\ crashes' = crashes+1 /\ phase' = "Recovery" /\ staged' = 0
         /\ seen' = savedSeen /\ scanned' = savedScanned /\ event' = "crash"
         /\ UNCHANGED <<gen,choice,physical,rootGen,edgeGen,savedSeen,savedScanned,
                        keep,sealed,commits>>
Recover == /\ phase = "Recovery"
           /\ phase' = (IF sealed THEN "Sealed" ELSE "Trace") /\ event' = "recover"
           /\ UNCHANGED <<gen,choice,staged,physical,rootGen,edgeGen,seen,scanned,
                          savedSeen,savedScanned,keep,sealed,crashes,commits>>
Next == (\E c \in 1..2 : Stage(c)) \/ Abort \/ Commit \/ (\E i \in Ids : Mark(i))
        \/ Checkpoint \/ Close \/ Seal \/ Retire \/ EarlyRetire \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
TypeOK == /\ gen \in Gens /\ commits = gen /\ staged \in 0..2
          /\ physical \subseteq Gens \X Ids /\ keep \subseteq Ids
EReadable == ~sealed => Records(0,Base) \subseteq physical
CurrentClosed == /\ rootGen = gen /\ edgeGen = gen
                 /\ Records(gen,Reach(choice)) \subseteq physical
ProgressSound == /\ scanned \subseteq seen /\ seen \subseteq Reach(0)
                 /\ savedScanned \subseteq savedSeen /\ savedSeen \subseteq Reach(0)
FinalSound == sealed => Reach(choice) \subseteq keep
NoInterleavedCommit == ~(event = "commit" /\ scanned # {} /\ scanned # Reach(0))
NoRecoveredCommit == ~(event = "recover" /\ commits > 0 /\ phase = "Trace")
NoRetainedGarbage == ~(sealed /\ commits > 0 /\ 3 \in keep)
=============================================================================
