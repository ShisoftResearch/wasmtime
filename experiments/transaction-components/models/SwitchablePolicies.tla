------------------------ MODULE SwitchablePolicies ------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Mode, InitialTable, Fault
ASSUME Mode \in {"Zero", "Redo", "Undo"}
ASSUME InitialTable \in {"On", "Off"}
ASSUME Fault \in {"None", "EarlyDecision", "NoUndo", "NoRedoReplay",
                 "StaleIndex", "ClobberE", "RedoWitness", "UndoWitness"}

Ids == {1, 2}
VARIABLES bodies, images, home, decision, stage, tableMode, indexIds,
          indexVersion, retainedE, crashed, recovered, repaired, event
vars == <<bodies, images, home, decision, stage, tableMode, indexIds,
          indexVersion, retainedE, crashed, recovered, repaired, event>>

(* Zero appends authoritative versions without a second value-image journal.
   Redo/undo images are separate from the mutable home. Commit decisions,
   bodies and per-object writes are atomic durable facts in this abstraction.
   Only quiescent host boundaries admit reads or index-mode changes. *)
Expected == IF decision THEN 1 ELSE 0
Quiescent == stage \in {"Idle", "Done"}
Current(i) == IF Mode = "Zero"
                THEN IF decision /\ i \in bodies THEN 1 ELSE 0
                ELSE home[i]

Init == /\ bodies = {} /\ images = {} /\ home = [i \in Ids |-> 0]
        /\ decision = FALSE /\ stage = "Idle" /\ tableMode = InitialTable
        /\ indexIds = IF InitialTable = "On" THEN Ids ELSE {}
        /\ indexVersion = 0 /\ retainedE = [i \in Ids |-> 0]
        /\ crashed = FALSE /\ recovered = FALSE /\ repaired = {} /\ event = "Init"

Begin == /\ stage = "Idle" /\ stage' = "Prepare" /\ event' = "Begin"
         /\ UNCHANGED <<bodies, images, home, decision, tableMode, indexIds,
                         indexVersion, retainedE, crashed, recovered, repaired>>

Prepare == /\ stage = "Prepare"
           /\ \E i \in Ids:
                 IF Mode = "Zero"
                   THEN /\ i \notin bodies /\ bodies' = bodies \cup {i}
                        /\ UNCHANGED images
                   ELSE /\ i \notin images /\ images' = images \cup {i}
                        /\ UNCHANGED bodies
           /\ event' = "Prepare"
           /\ UNCHANGED <<home, decision, stage, tableMode, indexIds,
                           indexVersion, retainedE, crashed, recovered, repaired>>

UndoWrite == /\ Mode = "Undo" /\ stage = "Prepare"
             /\ \E i \in Ids:
                   /\ home[i] = 0 /\ (i \in images \/ Fault = "NoUndo")
                   /\ home' = [home EXCEPT ![i] = 1]
                   /\ retainedE' = IF Fault = "ClobberE"
                                      THEN [retainedE EXCEPT ![i] = 1]
                                      ELSE retainedE
             /\ event' = "UndoWrite"
             /\ UNCHANGED <<bodies, images, decision, stage, tableMode, indexIds,
                             indexVersion, crashed, recovered, repaired>>

Publish == /\ stage = "Prepare"
           /\ ((IF Mode = "Zero" THEN bodies = Ids
                 ELSE IF Mode = "Redo" THEN images = Ids
                 ELSE images = Ids /\ home = [i \in Ids |-> 1]) \/
               Fault = "EarlyDecision")
           /\ decision' = TRUE /\ stage' = "Decided" /\ event' = "Publish"
           /\ UNCHANGED <<bodies, images, home, tableMode, indexIds, indexVersion,
                           retainedE, crashed, recovered, repaired>>

RedoWrite == /\ Mode = "Redo" /\ stage = "Decided"
             /\ \E i \in images:
                   /\ home[i] = 0 /\ home' = [home EXCEPT ![i] = 1]
             /\ event' = "RedoWrite"
             /\ UNCHANGED <<bodies, images, decision, stage, tableMode, indexIds,
                             indexVersion, retainedE, crashed, recovered, repaired>>

Finish == /\ stage = "Decided"
          /\ (Mode = "Zero" \/ home = [i \in Ids |-> 1])
          /\ stage' = "Done" /\ event' = "Finish"
          /\ indexVersion' = IF Fault = "StaleIndex" THEN indexVersion ELSE 1
          /\ indexIds' = IF tableMode = "On" THEN Ids ELSE {}
          /\ UNCHANGED <<bodies, images, home, decision, tableMode, retainedE,
                          crashed, recovered, repaired>>

Crash == /\ stage # "Recovering" /\ ~crashed
         /\ stage' = "Recovering" /\ crashed' = TRUE /\ indexIds' = {}
         /\ event' = "Crash"
         /\ UNCHANGED <<bodies, images, home, decision, tableMode, indexVersion,
                         retainedE, recovered, repaired>>

RepairNeeded(i) == (Mode = "Redo" /\ decision /\ home[i] = 0) \/
                   (Mode = "Undo" /\ ~decision /\ home[i] = 1)
Repair == /\ stage = "Recovering" /\ Fault # "NoRedoReplay"
          /\ \E i \in images:
                /\ RepairNeeded(i) /\ home' = [home EXCEPT ![i] = Expected]
                /\ repaired' = repaired \cup {i}
          /\ event' = "Repair"
          /\ UNCHANGED <<bodies, images, decision, stage, tableMode, indexIds,
                          indexVersion, retainedE, crashed, recovered>>

Recover == /\ stage = "Recovering"
           /\ ((\A i \in Ids: ~RepairNeeded(i)) \/ Fault = "NoRedoReplay")
           /\ stage' = "Done" /\ recovered' = TRUE
           /\ indexVersion' = Expected
           /\ indexIds' = IF tableMode = "On" THEN Ids ELSE {}
           /\ event' = "Recover"
           /\ UNCHANGED <<bodies, images, home, decision, tableMode, retainedE,
                           crashed, repaired>>

Switch == /\ Quiescent
          /\ tableMode' = IF tableMode = "On" THEN "Off" ELSE "On"
          /\ indexIds' = IF tableMode' = "On" THEN Ids ELSE {}
          /\ indexVersion' = Expected /\ event' = "Switch"
          /\ UNCHANGED <<bodies, images, home, decision, stage, retainedE,
                          crashed, recovered, repaired>>

Next == Begin \/ Prepare \/ UndoWrite \/ Publish \/ RedoWrite \/ Finish \/
        Crash \/ Repair \/ Recover \/ Switch
Spec == Init /\ [][Next]_vars

TypeOK == /\ bodies \subseteq Ids /\ images \subseteq Ids
          /\ home \in [Ids -> 0..1] /\ retainedE \in [Ids -> 0..1]
          /\ decision \in BOOLEAN /\ tableMode \in {"On", "Off"}
          /\ stage \in {"Idle", "Prepare", "Decided", "Done", "Recovering"}
          /\ indexIds \subseteq Ids /\ indexVersion \in 0..1
          /\ crashed \in BOOLEAN /\ recovered \in BOOLEAN /\ repaired \subseteq Ids
AcceptedRecoverable == decision =>
    IF Mode = "Zero" THEN bodies = Ids
    ELSE IF Mode = "Redo" THEN images = Ids
    ELSE home = [i \in Ids |-> 1]
UndoProtected == (Mode = "Undo" /\ ~decision) =>
                    \A i \in Ids: home[i] = 1 => i \in images
QuiescentReadsAccepted == Quiescent => \A i \in Ids: Current(i) = Expected
RetainedE == retainedE = [i \in Ids |-> 0]
IndexCorrect == /\ (tableMode = "Off" => indexIds = {})
                /\ (Quiescent /\ tableMode = "On" =>
                      indexIds = Ids /\ indexVersion = Expected)
NoRecoveredRedo == ~(event = "Recover" /\ Mode = "Redo" /\ decision /\ repaired # {})
NoRecoveredUndo == ~(event = "Recover" /\ Mode = "Undo" /\ ~decision /\ repaired # {})
=============================================================================
