--------------------------- MODULE CommitNoMove ---------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Backend, Graph, PromotedGraph, Policy, Witness
T == {1, 2}
VARIABLES phase, attached, guard, graph, kind, backing, refs, published, retried
vars == <<phase, attached, guard, graph, kind, backing, refs, published, retried>>
Init == /\ phase = [t \in T |-> "Idle"]
        /\ attached = {1} /\ guard = 0
        /\ graph = [t \in T |-> t \in Graph]
        /\ kind = [t \in T |-> "Unknown"]
        /\ backing = Backend
        /\ refs = [t \in T |-> "Resident"]
        /\ published = {} /\ retried = {}
Class(t) == IF backing = "Volatile" THEN "Volatile"
            ELSE IF graph[t] THEN "Move" ELSE "NoMove"
Attach == /\ guard = 0 /\ attached # T /\ attached' = T
          /\ UNCHANGED <<phase, guard, graph, kind, backing, refs, published, retried>>
Detach == /\ guard = 0 /\ 2 \in attached /\ phase[2] \in {"Idle", "Done", "Rejected"}
          /\ attached' = {1}
          /\ UNCHANGED <<phase, guard, graph, kind, backing, refs, published, retried>>
Start(t) == /\ t \in attached /\ phase[t] = "Idle"
            /\ phase' = [phase EXCEPT ![t] = "Raw"]
            /\ UNCHANGED <<attached, guard, graph, kind, backing, refs, published, retried>>
Prepare(t) == /\ phase[t] = "Raw"
              /\ graph' = [graph EXCEPT ![t] = @ \/ t \in PromotedGraph]
              /\ kind' = [kind EXCEPT ![t] =
                   IF Policy = "OldAlways" THEN "Move"
                   ELSE IF backing = "Volatile" THEN "Volatile"
                   ELSE IF graph[t] \/ (t \in PromotedGraph /\ Policy # "EarlyClass")
                        THEN "Move" ELSE "NoMove"]
              /\ phase' = [phase EXCEPT ![t] = "Prepared"]
              /\ UNCHANGED <<attached, guard, backing, refs, published, retried>>
Admit(t) == /\ phase[t] = "Prepared"
            /\ IF kind[t] = "Move" /\ Policy # "SkipMoveGuard"
                  THEN /\ attached = {t} /\ guard = 0 /\ guard' = t
                  ELSE guard' = guard
            /\ ~(backing = "Multi" /\ graph[t])
            /\ phase' = [phase EXCEPT ![t] = "Admitted"]
            /\ UNCHANGED <<attached, graph, kind, backing, refs, published, retried>>
Reject(t) == /\ phase[t] = "Prepared"
             /\ (backing = "Multi" /\ graph[t]) \/ (kind[t] = "Move" /\ attached # {t})
             /\ phase' = [phase EXCEPT ![t] = "Rejected"]
             /\ UNCHANGED <<attached, guard, graph, kind, backing, refs, published, retried>>
Install(t) == /\ phase[t] = "Admitted"
              /\ phase' = [phase EXCEPT ![t] = "Installed"]
              /\ UNCHANGED <<attached, guard, graph, kind, backing, refs, published, retried>>
Publish(t) == /\ phase[t] = "Installed"
              /\ phase' = [phase EXCEPT ![t] = "Published"]
              /\ published' = published \cup {t}
              /\ refs' = IF Policy = "FakeOffset" /\ backing = "Volatile" /\ graph[t]
                            THEN [refs EXCEPT ![t] = "Physical"] ELSE refs
              /\ UNCHANGED <<attached, guard, graph, kind, backing, retried>>
Finish(t) == /\ phase[t] = "Published"
             /\ phase' = [phase EXCEPT ![t] = "Done"]
             /\ refs' = IF backing # "Volatile" /\ graph[t]
                           THEN [refs EXCEPT ![t] = "Physical"] ELSE refs
             /\ guard' = IF guard = t THEN 0 ELSE guard
             /\ UNCHANGED <<attached, graph, kind, backing, published, retried>>
Park(t) == /\ phase[t] \in {"Admitted", "Installed"} /\ t \notin retried
           /\ phase' = [phase EXCEPT ![t] = "Parked"]
           /\ guard' = IF guard = t THEN 0 ELSE guard
           /\ retried' = retried \cup {t}
           /\ UNCHANGED <<attached, graph, kind, backing, refs, published>>
Resume(t) == /\ phase[t] = "Parked"
             /\ phase' = [phase EXCEPT ![t] = IF Policy = "ResumeWithoutGuard"
                                                THEN "Installed" ELSE "Prepared"]
             /\ UNCHANGED <<attached, guard, graph, kind, backing, refs, published, retried>>
DropGuard == /\ Policy = "DropBeforeFix" /\ guard # 0 /\ phase[guard] = "Published"
             /\ guard' = 0
             /\ UNCHANGED <<phase, attached, graph, kind, backing, refs, published, retried>>
ChangeBackend == /\ Policy = "BackendDrift" /\ backing = "Volatile"
                 /\ \E t \in T : phase[t] = "Admitted" /\ graph[t]
                 /\ backing' = "Native"
                 /\ UNCHANGED <<phase, attached, guard, graph, kind, refs, published, retried>>
Next == Attach \/ Detach \/ DropGuard \/ ChangeBackend \/
        (\E t \in T : Start(t) \/ Prepare(t) \/ Admit(t) \/ Reject(t) \/ Install(t) \/
                        Publish(t) \/ Finish(t) \/ Park(t) \/ Resume(t))
Spec == Init /\ [][Next]_vars
TypeOK == /\ phase \in [T -> {"Idle", "Raw", "Prepared", "Admitted", "Installed", "Published", "Parked", "Done", "Rejected"}]
          /\ attached \subseteq T /\ guard \in T \cup {0}
          /\ graph \in [T -> BOOLEAN] /\ kind \in [T -> {"Unknown", "Volatile", "NoMove", "Move"}]
          /\ backing \in {"Volatile", "Native", "Multi"}
          /\ refs \in [T -> {"Resident", "Physical"}]
          /\ published \subseteq T /\ retried \subseteq T
ClassSound == \A t \in T : phase[t] \in {"Prepared", "Admitted", "Installed", "Published", "Parked", "Done"}
                            => (kind[t] = Class(t) \/ Policy = "OldAlways")
ExclusiveMoves == \A t \in T : (backing # "Volatile" /\ graph[t] /\
                                  phase[t] \in {"Admitted", "Installed", "Published"})
                                => (guard = t /\ attached = {t})
VolatileStable == backing = "Volatile" => \A t \in T : refs[t] = "Resident"
NoMultiRegionMove == backing = "Multi" => \A t \in T : graph[t] => t \notin published
NotWitness == CASE Witness = "Overlap" -> ~(phase[1] = "Installed" /\ phase[2] = "Installed")
               [] Witness = "OldReject" -> ~(attached = T /\ phase[1] = "Rejected" /\ ~graph[1])
               [] Witness = "VolatileRoot" -> ~(phase[1] = "Done" /\ graph[1] /\ refs[1] = "Resident")
               [] Witness = "DurableMove" -> ~(phase[1] = "Done" /\ refs[1] = "Physical")
               [] Witness = "Retry" -> ~(phase[1] = "Done" /\ 1 \in retried)
               [] OTHER -> TRUE
=============================================================================
