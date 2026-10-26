---------------------------- MODULE Checkpoint ----------------------------
EXTENDS Integers, FiniteSets

CONSTANTS Fault, AllowCrashes
VARIABLES durable, staged, manifests, retired, mode, selected, recovered
vars == <<durable, staged, manifests, retired, mode, selected, recovered>>

Generations == 0..2
Ranges == {"A", "B", "E"}
Pages == {"r0", "i0", "a0", "r1", "i1", "a1",
          "r2", "i2", "b", "b2"}
Nodes == Pages \cup {"source"}
Root(g) == CASE g = 0 -> "r0" [] g = 1 -> "r1" [] OTHER -> "r2"
Index(g) == CASE g = 0 -> "i0" [] g = 1 -> "i1" [] OTHER -> "i2"
MarkA(g) == IF g = 0 THEN "a0" ELSE "a1"
MarkB(g) == IF g = 2 THEN "b2" ELSE "b"

\* Immutable graph: r -> index -> mark page -> optional log source.
\* Generations 0/1 share b; generations 1/2 share a1. E is explicitly empty.
Edges(n) == CASE n = "r0" -> {"i0"}
             [] n = "r1" -> {"i1"}
             [] n = "r2" -> {"i2"}
             [] n = "i0" -> {"a0", "b"}
             [] n = "i1" -> {"a1", "b"}
             [] n = "i2" -> {"a1", "b2"}
             [] n = "b" -> {"source"}
             [] OTHER -> {}
Children(ns) == UNION {Edges(n) : n \in ns}
Closure(ns) == ns \cup Children(ns) \cup Children(Children(ns))
              \cup Children(Children(Children(ns)))
Dependencies(gs) == Closure({Root(g) : g \in gs})
Latest == CHOOSE g \in manifests : \A h \in manifests : h <= g
Needed == Dependencies(manifests)
OldNodes == Dependencies(retired)
Expected(g, r) == IF r = "E" THEN {}
                  ELSE IF r = "A" THEN
                    (IF g = 0 THEN {"x"} ELSE {"x", "y"})
                  ELSE {"z"}
Readable(g, r) == /\ {Root(g), Index(g)} \subseteq durable
                  /\ CASE r = "A" -> MarkA(g) \in durable
                       [] r = "B" -> /\ MarkB(g) \in durable
                                     /\ (g = 2 \/ "source" \in durable)
                       [] OTHER -> TRUE
Lookup(g, r) == IF Readable(g, r) THEN Expected(g, r)
                ELSE IF Fault = "emptyOnMissing" THEN {} ELSE {"unknown"}

Init == /\ durable = Dependencies({0})
        /\ staged = {}
        /\ manifests = {0}
        /\ retired = {}
        /\ mode = "running"
        /\ selected = -1
        /\ recovered = [r \in Ranges |-> {"unknown"}]

Stage(p) == /\ mode = "running" /\ Latest < 2
            /\ p \in (Dependencies({Latest + 1}) \cap Pages) \ durable
            /\ p \notin staged
            /\ staged' = staged \cup {p}
            /\ UNCHANGED <<durable, manifests, retired, mode, selected, recovered>>
Flush(p) == /\ mode = "running" /\ p \in staged
            /\ durable' = durable \cup {p}
            /\ staged' = staged \ {p}
            /\ UNCHANGED <<manifests, retired, mode, selected, recovered>>
Publish == /\ mode = "running" /\ Latest < 2
           /\ IF Fault = "prematurePublish"
                 THEN Root(Latest + 1) \in durable
                 ELSE Dependencies({Latest + 1}) \subseteq durable
           /\ manifests' = manifests \cup {Latest + 1}
           /\ UNCHANGED <<durable, staged, retired, mode, selected, recovered>>
Drop(g) == /\ mode = "running" /\ g \in manifests /\ g < Latest
           /\ manifests' = manifests \ {g}
           /\ retired' = retired \cup {g}
           /\ UNCHANGED <<durable, staged, mode, selected, recovered>>
Trim(n) == /\ mode = "running" /\ n \in OldNodes \cap durable
           /\ n \notin staged
           /\ (n \notin Needed
                \/ (0 \in retired /\ Latest = 1
                    /\ ((Fault = "trimSharedPage" /\ n = "b")
                        \/ (Fault = "trimSharedSource" /\ n = "source")
                        \/ (Fault = "emptyOnMissing" /\ n = "b"))))
           /\ durable' = durable \ {n}
           /\ UNCHANGED <<staged, manifests, retired, mode, selected, recovered>>

\* Crash loses only RAM writes. A committed manifest remains authoritative;
\* missing committed dependencies cause an error, never fallback to empty.
Crash == /\ AllowCrashes /\ mode = "running"
         /\ mode' = "crashed" /\ staged' = {}
         /\ UNCHANGED <<durable, manifests, retired, selected, recovered>>
Recover == /\ mode = "crashed"
           /\ selected' = Latest
           /\ recovered' = [r \in Ranges |-> Lookup(Latest, r)]
           /\ mode' = IF Dependencies({Latest}) \subseteq durable
                         THEN "recovered" ELSE "error"
           /\ UNCHANGED <<durable, staged, manifests, retired>>
Resume == /\ mode = "recovered" /\ mode' = "running"
          /\ selected' = -1
          /\ recovered' = [r \in Ranges |-> {"unknown"}]
          /\ UNCHANGED <<durable, staged, manifests, retired>>
Next == (\E p \in Pages : Stage(p) \/ Flush(p)) \/ Publish
        \/ (\E g \in Generations : Drop(g))
        \/ (\E n \in Nodes : Trim(n)) \/ Crash \/ Recover \/ Resume
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ (\A p \in Pages : WF_vars(Stage(p)) /\ WF_vars(Flush(p)))
            /\ WF_vars(Publish) /\ (\A g \in Generations : WF_vars(Drop(g)))
            /\ (\A n \in Nodes : WF_vars(Trim(n)))

TypeOK == /\ durable \subseteq Nodes /\ staged \subseteq Pages
          /\ manifests \subseteq Generations /\ manifests # {}
          /\ retired \subseteq Generations /\ retired \cap manifests = {}
          /\ mode \in {"running", "crashed", "recovered", "error"}
          /\ selected \in -1..2
          /\ recovered \in [Ranges -> SUBSET {"unknown", "x", "y", "z"}]
CheckpointDependenciesDurable == Needed \subseteq durable
SourceInfoReconstructible ==
    \A g \in manifests : \A r \in Ranges : Readable(g, r)
NoUnsafeTrim == (OldNodes \ durable) \subseteq (OldNodes \ Needed)
RecoverySelectsLatest == mode \in {"recovered", "error"} => selected = Latest
RecoveryExact == mode \in {"recovered", "error"} =>
    /\ mode = "recovered"
    /\ recovered = [r \in Ranges |-> Expected(Latest, r)]
MissingPagesNotEmpty == mode \in {"recovered", "error"} =>
    \A r \in Ranges : ~Readable(Latest, r) => recovered[r] = {"unknown"}
EventuallyConsolidated == <>(manifests = {2} /\ durable = Dependencies({2}))
=============================================================================
