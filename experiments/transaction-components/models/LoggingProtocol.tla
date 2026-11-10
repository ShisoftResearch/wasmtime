-------------------------- MODULE LoggingProtocol --------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Protocol, Fault
ASSUME Protocol \in {"Whole", "Delta"}
ASSUME Fault \in {"None", "EarlyDecision", "DropBase", "OverwriteE", "Witness"}

VARIABLES bodies, accepted, ram, stage, recovering, crashed, recovered,
          committedAfterRecovery, event

vars == <<bodies, accepted, ram, stage, recovering, crashed, recovered,
          committedAfterRecovery, event>>

(* A delta names its exact predecessor. Whole versions are self contained.
   Version 0 is the immutable GC E record. Bodies and decisions are separate
   durable facts; staged RAM, acknowledgment and recovery are not decisions. *)
Dependencies(v) == IF Protocol = "Delta" THEN 0..v ELSE {v}
Required == Dependencies(accepted) \cup {0}

Init == /\ bodies = {0}
        /\ accepted = 0
        /\ ram = 0
        /\ stage = "Idle"
        /\ recovering = FALSE
        /\ crashed = FALSE
        /\ recovered = FALSE
        /\ committedAfterRecovery = FALSE
        /\ event = "Init"

Begin == /\ ~recovering /\ stage = "Idle" /\ accepted < 2
         /\ stage' = "Prepared" /\ event' = "Begin"
         /\ UNCHANGED <<bodies, accepted, ram, recovering, crashed, recovered,
                         committedAfterRecovery>>

PersistBody == /\ ~recovering /\ stage = "Prepared"
               /\ bodies' = (bodies \cup {accepted + 1})
                             \ (IF Fault = "OverwriteE" THEN {0} ELSE {})
               /\ stage' = "Body" /\ event' = "PersistBody"
               /\ UNCHANGED <<accepted, ram, recovering, crashed, recovered,
                               committedAfterRecovery>>

Publish == /\ ~recovering
           /\ (stage = "Body" \/ (Fault = "EarlyDecision" /\ stage = "Prepared"))
           /\ accepted' = accepted + 1 /\ stage' = "Decision"
           /\ committedAfterRecovery' = (committedAfterRecovery \/ recovered)
           /\ event' = "Publish"
           /\ UNCHANGED <<bodies, ram, recovering, crashed, recovered>>

InstallAndAcknowledge == /\ ~recovering /\ stage = "Decision"
                         /\ ram' = accepted /\ stage' = "Idle"
                         /\ event' = "InstallAndAcknowledge"
                         /\ UNCHANGED <<bodies, accepted, recovering, crashed,
                                         recovered, committedAfterRecovery>>

Abort == /\ ~recovering /\ stage \in {"Prepared", "Body"}
         /\ stage' = "Idle" /\ event' = "Abort"
         /\ UNCHANGED <<bodies, accepted, ram, recovering, crashed, recovered,
                         committedAfterRecovery>>

Crash == /\ ~recovering /\ ~crashed
         /\ recovering' = TRUE /\ crashed' = TRUE /\ ram' = 3
         /\ stage' = "Idle" /\ event' = "Crash"
         /\ UNCHANGED <<bodies, accepted, recovered, committedAfterRecovery>>

Recover == /\ recovering
           /\ recovering' = FALSE /\ recovered' = TRUE /\ ram' = accepted
           /\ event' = "Recover"
           /\ UNCHANGED <<bodies, accepted, stage, crashed, committedAfterRecovery>>

Reclaim == /\ ~recovering /\ stage = "Idle"
           /\ \E v \in bodies:
                 /\ (v \notin Required \/
                     (Fault = "DropBase" /\ Protocol = "Delta" /\ accepted = 2 /\ v = 1))
                 /\ bodies' = bodies \ {v}
           /\ event' = "Reclaim"
           /\ UNCHANGED <<accepted, ram, stage, recovering, crashed, recovered,
                           committedAfterRecovery>>

Next == Begin \/ PersistBody \/ Publish \/ InstallAndAcknowledge \/ Abort \/
        Crash \/ Recover \/ Reclaim
Spec == Init /\ [][Next]_vars

TypeOK == /\ bodies \subseteq 0..2 /\ accepted \in 0..2 /\ ram \in 0..3
          /\ stage \in {"Idle", "Prepared", "Body", "Decision"}
          /\ recovering \in BOOLEAN /\ crashed \in BOOLEAN
          /\ recovered \in BOOLEAN /\ committedAfterRecovery \in BOOLEAN
AcceptedDecodable == Dependencies(accepted) \subseteq bodies
RetainedEAvailable == 0 \in bodies
IdleReadsAccepted == (~recovering /\ stage = "Idle") => ram = accepted
NoRestartedPublication == ~committedAfterRecovery
=============================================================================
