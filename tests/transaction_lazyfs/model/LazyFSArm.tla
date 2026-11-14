---------------------------- MODULE LazyFSArm ----------------------------
CONSTANT EarlyGo
VARIABLES worker, validSeen, installed, barrierSent, barrierSeen, go
vars == <<worker, validSeen, installed, barrierSent, barrierSeen, go>>
Init == /\ worker = "parse" /\ validSeen = FALSE /\ installed = FALSE
        /\ barrierSent = FALSE /\ barrierSeen = FALSE /\ go = FALSE
ValidLog == /\ worker = "parse"
            /\ worker' = "install" /\ validSeen' = TRUE
            /\ UNCHANGED <<installed, barrierSent, barrierSeen, go>>
Install == /\ worker = "install"
           /\ installed' = TRUE /\ worker' = "nextRead"
           /\ UNCHANGED <<validSeen, barrierSent, barrierSeen, go>>
\* Sending only after the first command's log separates FIFO reads; commands
\* must each be one short newline-terminated write from the sole controller.
SendBarrier == /\ validSeen /\ ~barrierSent
               /\ barrierSent' = TRUE
               /\ UNCHANGED <<worker, validSeen, installed, barrierSeen, go>>
ProcessBarrier == /\ worker = "nextRead" /\ barrierSent
                  /\ worker' = "done" /\ barrierSeen' = TRUE
                  /\ UNCHANGED <<validSeen, installed, barrierSent, go>>
ReleaseGo == /\ ~go /\ (IF EarlyGo THEN validSeen ELSE barrierSeen)
             /\ go' = TRUE
             /\ UNCHANGED <<worker, validSeen, installed, barrierSent, barrierSeen>>
Next == ValidLog \/ Install \/ SendBarrier \/ ProcessBarrier \/ ReleaseGo
Spec == Init /\ [][Next]_vars
ArmedBeforeGo == go => installed
=============================================================================
