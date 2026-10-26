-------------------------- MODULE CommittedCuts ---------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Streams, Length, MaxAppended, Fault, AllowCrashes
Tx == Streams \X (1..Length)
Cuts == [Streams -> 0..Length]
Parts(t) == {<<t, "log">>, <<t, "image">>, <<t, "layout">>}
AllSources == UNION {Parts(t) : t \in Tx}
Covered(c) == {t \in Tx : t[2] <= c[t[1]]}
Zero == [s \in Streams |-> 0]
VARIABLES appended, committed, applied, sources, cut, info,
          frozen, candidate, snapshot, pageDurable, mode, recovered
vars == <<appended, committed, applied, sources, cut, info,
          frozen, candidate, snapshot, pageDurable, mode, recovered>>

Init == /\ appended = {} /\ committed = {} /\ applied = {}
        /\ sources = {} /\ cut = Zero /\ info = {}
        /\ frozen = FALSE /\ candidate = Zero /\ snapshot = {}
        /\ pageDurable = FALSE /\ mode = "running" /\ recovered = {}

\* Append positions are physical positions, NOT commit order. A later position
\* may commit before an earlier provisional transaction in the same stream.
Append(t) == /\ mode = "running" /\ t \notin appended
             /\ Cardinality(appended) < MaxAppended
             /\ {<<t[1], p>> : p \in 1..(t[2]-1)} \subseteq appended
             /\ appended' = appended \cup {t}
             /\ sources' = sources \cup Parts(t)
             /\ UNCHANGED <<committed, applied, cut, info, frozen, candidate,
                             snapshot, pageDurable, mode, recovered>>
Commit(t) == /\ mode = "running" /\ t \in appended \ committed
             /\ Parts(t) \subseteq sources
             /\ committed' = committed \cup {t}
             /\ UNCHANGED <<appended, applied, sources, cut, info, frozen,
                             candidate, snapshot, pageDurable, mode, recovered>>
Consume(t) == /\ mode = "running" /\ t \in committed \ applied
              /\ Parts(t) \subseteq sources
              /\ applied' = applied \cup {t}
              /\ UNCHANGED <<appended, committed, sources, cut, info, frozen,
                              candidate, snapshot, pageDurable, mode, recovered>>

Freeze(c) == /\ mode = "running" /\ ~frozen
             /\ \A s \in Streams : c[s] >= cut[s]
             /\ c # cut
             /\ Covered(c) \subseteq appended
             /\ Covered(c) \cap committed \subseteq applied
             /\ (Fault = "rawCut" \/ Covered(c) \subseteq committed)
             /\ frozen' = TRUE /\ candidate' = c
             /\ snapshot' = Covered(c) \cap applied
             /\ UNCHANGED <<appended, committed, applied, sources, cut, info,
                             pageDurable, mode, recovered>>
Persist == /\ mode = "running" /\ frozen /\ ~pageDurable
           /\ pageDurable' = TRUE
           /\ UNCHANGED <<appended, committed, applied, sources, cut, info,
                           frozen, candidate, snapshot, mode, recovered>>
Publish == /\ mode = "running" /\ frozen /\ pageDurable
           /\ cut' = candidate /\ info' = snapshot
           /\ frozen' = FALSE /\ candidate' = Zero /\ snapshot' = {}
           /\ pageDurable' = FALSE
           /\ UNCHANGED <<appended, committed, applied, sources, mode, recovered>>
Trim(t, p) == /\ mode = "running" /\ p \in Parts(t) \cap sources
              /\ ((t \in info /\ t \in Covered(cut))
                   \/ (Fault = "volatileTrim" /\ t \in applied)
                   \/ (Fault = "unpublishedTrim" /\ frozen /\ pageDurable
                       /\ t \in snapshot))
              /\ sources' = sources \ {p}
              /\ UNCHANGED <<appended, committed, applied, cut, info, frozen,
                              candidate, snapshot, pageDurable, mode, recovered>>

Crash == /\ AllowCrashes /\ mode = "running" /\ mode' = "crashed"
         /\ applied' = {} /\ frozen' = FALSE /\ candidate' = Zero
         /\ snapshot' = {} /\ pageDurable' = FALSE /\ recovered' = {}
         /\ UNCHANGED <<appended, committed, sources, cut, info>>
Replayable == {t \in committed \ Covered(cut) : Parts(t) \subseteq sources}
Recover == /\ mode = "crashed"
           /\ recovered' = info \cup Replayable
           /\ applied' = info \cup Replayable
           /\ mode' = IF info \cup Replayable = committed
                         THEN "recovered" ELSE "error"
           /\ UNCHANGED <<appended, committed, sources, cut, info, frozen,
                           candidate, snapshot, pageDurable>>
Resume == /\ mode = "recovered" /\ mode' = "running" /\ recovered' = {}
          /\ UNCHANGED <<appended, committed, applied, sources, cut, info,
                          frozen, candidate, snapshot, pageDurable>>
Next == (\E t \in Tx : Append(t) \/ Commit(t) \/ Consume(t)
                       \/ (\E p \in Parts(t) : Trim(t, p)))
        \/ (\E c \in Cuts : Freeze(c)) \/ Persist \/ Publish
        \/ Crash \/ Recover \/ Resume
Spec == Init /\ [][Next]_vars
FairSpec == Spec
    /\ (\A t \in Tx : WF_vars(Append(t)) /\ WF_vars(Commit(t))
          /\ WF_vars(Consume(t)) /\ (\A p \in Parts(t) : WF_vars(Trim(t, p))))
    /\ (\A c \in Cuts : WF_vars(Freeze(c)))
    /\ WF_vars(Persist) /\ WF_vars(Publish)

TypeOK == /\ appended \subseteq Tx /\ committed \subseteq appended
          /\ applied \subseteq committed /\ sources \subseteq AllSources
          /\ cut \in Cuts /\ info \subseteq committed
          /\ frozen \in BOOLEAN /\ candidate \in Cuts
          /\ snapshot \subseteq committed /\ pageDurable \in BOOLEAN
          /\ mode \in {"running", "crashed", "recovered", "error"}
          /\ recovered \subseteq committed
CommittedBoundaries == Covered(cut) \subseteq committed
MaterializedCoveredFrontier == info = Covered(cut)
NoSkippedLateCommit == committed \cap Covered(cut) \subseteq info
SourceInfoReconstructible ==
    \A t \in committed \ info : Parts(t) \subseteq sources
NoUnsafeTrim == \A t \in appended :
    ~Parts(t) \subseteq sources => t \in info /\ t \in Covered(cut)
RecoveryExact == mode \in {"recovered", "error"} =>
    mode = "recovered" /\ recovered = committed
EventuallyDrained == <>[](committed \subseteq info /\
    \A t \in committed : Parts(t) \cap sources = {})
=============================================================================
