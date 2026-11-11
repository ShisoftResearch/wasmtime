---------------------- MODULE PreparedMaintenance ----------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
Ids == {1, 2, 3}
VARIABLE s
vars == <<s>>
Stamp == <<s.store, s.frontier, s.authority>>
Init == s = [phase |-> "Idle", store |-> 1, frontier |-> 0,
             authority |-> 0, live |-> {1}, cut |-> <<0,0,0>>,
             cutLive |-> {}, plan |-> {}, pinned |-> FALSE,
             proof |-> {}, reclaimed |-> {}, crashed |-> FALSE,
             staleRejected |-> FALSE, overlap |-> FALSE, recovered |-> FALSE]
Open == s.phase \in {"Idle", "Preparing", "Ready"}
Begin == /\ s.phase = "Idle"
         /\ s' = [s EXCEPT !.phase = "Preparing", !.cut = Stamp,
                    !.cutLive = s.live, !.plan = {}, !.pinned = TRUE]
ReadOne == /\ s.phase = "Preparing"
           /\ \E id \in (Ids \ s.cutLive) \ s.plan :
                s' = [s EXCEPT !.plan = @ \cup {id}]
Finish == /\ s.phase = "Preparing" /\ s.plan = Ids \ s.cutLive
          /\ s' = [s EXCEPT !.phase = "Ready"]
Commit == /\ (Open \/ (Fault = "CommitAfterCheck" /\ s.phase = "Exclusive"))
          /\ s.frontier < 2
          /\ \E live \in {{1}, {1,2}, {1,3}} :
              s' = [s EXCEPT !.frontier = @ + 1, !.live = live,
                       !.overlap = @ \/ s.phase = "Preparing"]
(* Host and volatile roots can change without an accepted publication. *)
ExposeHostRoot == /\ Open /\ s.live = {1}
                  /\ s' = [s EXCEPT !.live = {1,2}]
DropHostRoot == /\ Open /\ s.live = {1,2}
                /\ s' = [s EXCEPT !.live = {1}]
ChangeAuthority == /\ Open /\ s.authority = 0
                   /\ s' = [s EXCEPT !.authority = 1]
ChangeStore == /\ s.phase \in {"Idle","Ready"} /\ s.store = 1
               /\ s' = [s EXCEPT !.store = 2, !.live = {1,2}]
EarlyRelease == /\ Fault = "Unpin" /\ s.phase = "Preparing" /\ s.pinned
                /\ s' = [s EXCEPT !.pinned = FALSE]
CanInstall == /\ (s.cut[1] = s.store \/ Fault = "IgnoreStore")
              /\ (s.cut[2] = s.frontier \/ Fault = "IgnoreFrontier")
              /\ (s.cut[3] = s.authority \/ Fault = "IgnoreAuthority")
              /\ (s.live \subseteq s.cutLive \/ Fault = "IgnoreRuntimeRoots")
Install == /\ s.phase = "Ready" /\ CanInstall
           /\ s' = [s EXCEPT !.phase = "Exclusive"]
Reject == /\ s.phase = "Ready" /\ ~CanInstall
          /\ s' = [s EXCEPT !.phase = "Idle", !.pinned = FALSE,
                     !.staleRejected = TRUE, !.plan = {}]
Seal == /\ s.phase = "Exclusive"
        /\ s' = [s EXCEPT !.phase = "Sealed", !.proof = s.plan,
                   !.pinned = FALSE]
Reclaim == /\ (s.phase = "Sealed" \/
                 (Fault = "PresealRetire" /\ s.phase = "Exclusive"))
           /\ \E id \in (IF s.phase = "Sealed" THEN s.proof ELSE s.plan) \ s.reclaimed :
                s' = [s EXCEPT !.reclaimed = @ \cup {id}]
Crash == /\ ~s.crashed
         /\ s' = [s EXCEPT !.crashed = TRUE, !.pinned = FALSE, !.plan = {},
                    !.phase = IF @ = "Sealed" THEN "RecoverSeal" ELSE "RecoverIdle"]
Recover == /\ s.phase \in {"RecoverSeal","RecoverIdle"}
           /\ s' = [s EXCEPT !.phase = IF @ = "RecoverSeal" THEN "Sealed" ELSE "Idle",
                       !.recovered = (s.phase = "RecoverSeal")]
Next == Begin \/ ReadOne \/ Finish \/ Commit \/ ChangeAuthority \/ ChangeStore
        \/ ExposeHostRoot \/ DropHostRoot
        \/ EarlyRelease \/ Install \/ Reject \/ Seal \/ Reclaim \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
WorkerProtected == s.phase = "Preparing" => s.pinned
ExactInstall == s.phase = "Exclusive" => s.cut = Stamp /\ s.live \subseteq s.cutLive
SealSound == s.proof \cap s.live = {}
RetirementAuthorized == s.reclaimed \subseteq s.proof
NoOverlap == ~s.overlap
NoStaleRejection == ~s.staleRejected
NoRecoveredRetirement == ~(s.recovered /\ s.reclaimed # {})
========================================================================
