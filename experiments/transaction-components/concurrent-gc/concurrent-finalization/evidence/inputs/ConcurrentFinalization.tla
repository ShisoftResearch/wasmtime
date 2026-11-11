-------------------- MODULE ConcurrentFinalization --------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Addressing, Fault
VARIABLE s
vars == <<s>>

(* Source 1 is E-live. Source 2 is a potential old retirement candidate.
   Source 3 is a post-cut application version. Source 4 is a GC copy of 1.
   Protecting 2 also protects its closure, whose only other source is 1.
   Source/root discovery and durable atomicity are protocol assumptions. *)
Init == s = [phase |-> "Prepare", seal |-> FALSE, app |-> "Idle",
             appLog |-> FALSE, root2 |-> FALSE, guard2 |-> FALSE,
             reader |-> 0, freed |-> {}, copy |-> FALSE,
             copyDurable |-> FALSE, moveSeal |-> FALSE,
             moveChecked |-> FALSE, sealVersion |-> 0,
             version |-> 0, location |-> 1, crashed |-> FALSE,
             recovered |-> FALSE, overlap |-> FALSE]
Running == s.phase \in {"Prepare", "Sealed", "Done"}

(* Publication reserves protection under the same interlock as retirement.
   Exposure from an already retired generation is rejected. *)
Protect == /\ Running /\ s.app = "Idle"
           /\ (2 \notin s.freed \/ Fault = "ResurrectRetired")
           /\ s' = [s EXCEPT !.app = "Protected",
                      !.guard2 = Fault # "OmitBarrier"]
Commit == /\ Running /\ s.app = "Protected"
          /\ s' = [s EXCEPT !.appLog = TRUE, !.app = "Committed",
                     !.overlap = @ \/ s.phase = "Sealed"]
Expose == /\ Running /\ s.app = "Committed"
          /\ s' = [s EXCEPT !.root2 = TRUE, !.app = "Exposed",
                     !.version = 1, !.location = 3]
Seal == /\ s.phase = "Prepare"
        /\ s' = [s EXCEPT !.seal = TRUE, !.phase = "Sealed"]
Finish == /\ s.phase = "Sealed"
          /\ s' = [s EXCEPT !.phase = "Done"]

Read == /\ Running /\ s.reader = 0
        /\ \E source \in {s.location, 2} \ s.freed :
             s' = [s EXCEPT !.reader = source]
Release == /\ Running /\ s.reader # 0
           /\ s' = [s EXCEPT !.reader = 0]

PrepareCopy == /\ Running /\ Addressing = "Table"
               /\ ~s.copy /\ ~s.appLog
               /\ s' = [s EXCEPT !.copy = TRUE]
FlushCopy == /\ Running /\ s.copy /\ ~s.copyDurable
             /\ s' = [s EXCEPT !.copyDurable = TRUE]
(* The comparison and durable decision are one serialized publication action.
   A process-local directory CAS performed later is insufficient. *)
SealMove == /\ Running /\ Addressing = "Table"
            /\ s.copy /\ ~s.moveSeal
            /\ (s.copyDurable \/ Fault = "UnflushedCopy")
            /\ (~s.appLog \/ Fault = "StaleDurableDecision")
            /\ s' = [s EXCEPT !.moveSeal = TRUE,
                       !.sealVersion = IF s.appLog THEN 1 ELSE 0]
InstallMove == /\ Running /\ s.moveSeal /\ ~s.moveChecked
               /\ s' = [s EXCEPT !.moveChecked = TRUE,
                    !.version = IF (s.version = 0 /\ s.location = 1)
                                   \/ Fault = "UnconditionalInstall"
                                THEN 0 ELSE @,
                    !.location = IF (s.version = 0 /\ s.location = 1)
                                    \/ Fault = "UnconditionalInstall"
                                 THEN 4 ELSE @]

ReclaimDead == /\ Running /\ 2 \notin s.freed
               /\ (s.seal \/ Fault = "PresealFree")
               /\ ~s.guard2
               /\ (s.reader # 2 \/ Fault = "IgnoreReader")
               /\ s' = [s EXCEPT !.freed = @ \cup {2}]
ReclaimOld == /\ Running /\ Addressing = "Table"
              /\ s.seal /\ s.moveSeal /\ s.location # 1
              /\ (s.reader # 1 \/ Fault = "IgnoreReader")
              /\ 1 \notin s.freed
              /\ s' = [s EXCEPT !.freed = @ \cup {1}]

Crash == /\ Running /\ ~s.crashed
         /\ s' = [s EXCEPT !.phase = "Recovery", !.crashed = TRUE,
                    !.guard2 = FALSE, !.reader = 0]
Recover == /\ s.phase = "Recovery"
           /\ s' = [s EXCEPT !.phase = IF s.seal THEN "Sealed" ELSE "Prepare",
                    !.recovered = TRUE,
                    !.guard2 = s.appLog /\ Fault # "DropSuffix",
                    !.root2 = s.appLog,
                    !.app = IF s.appLog THEN "Exposed" ELSE "Idle",
                    !.version = IF s.appLog /\ Fault # "DropSuffix"
                                THEN 1 ELSE 0,
                    !.location = IF s.appLog /\ Fault # "DropSuffix" THEN 3
                                 ELSE IF s.moveSeal THEN 4 ELSE 1]

Next == Protect \/ Commit \/ Expose \/ Seal \/ Finish \/ Read \/ Release
        \/ PrepareCopy \/ FlushCopy \/ SealMove \/ InstallMove
        \/ ReclaimDead \/ ReclaimOld \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars

Authorized == s.freed = {} \/ s.seal
ReadersSafe == s.reader = 0 \/ s.reader \notin s.freed
RootsSafe == (s.appLog => 2 \notin s.freed)
             /\ (Running => s.location \notin s.freed)
LatestVisible == Running /\ s.app = "Exposed" => s.version = 1
DurableCopy == s.moveSeal => s.copyDurable /\ s.sealVersion = 0
NewStorageSafe == 3 \notin s.freed /\ 4 \notin s.freed
NoCommitDuringClosing == ~s.overlap
NoRecoveryProgress == ~(s.recovered /\ s.phase = "Done" /\ s.appLog)
NoMovedReader == ~(s.reader = 1 /\ s.location = 4 /\ s.moveSeal)
NoDeadReclaimed == 2 \notin s.freed
=======================================================================
