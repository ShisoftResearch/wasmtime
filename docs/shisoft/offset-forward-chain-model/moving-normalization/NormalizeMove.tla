--------------------------- MODULE NormalizeMove ---------------------------
EXTENDS Naturals, Integers, FiniteSets
CONSTANTS Fault, Witness, KeepOldReader
\* Physical words are distinct generation-qualified locations, not ObjectIds.
\* 1/2/3 = old child versions; 4 = unchanged parent; 5/6/7 = E/current/parent copies.
\* 8 = a later application update to current anchor 6.
Old == {1, 2, 3, 4}
Copies == {5, 6, 7}
Nodes == 1..8
Child == {1, 2, 3, 5, 6, 8}
Value(n) == CASE n \in {1,5} -> 10 [] n = 2 -> 20
             [] n \in {3,6} -> 30 [] n = 8 -> 40 [] OTHER -> -1
Stamp(n) == CASE n \in {1,5} -> 1 [] n = 2 -> 2
             [] n \in {3,6} -> 3 [] n = 8 -> 4 [] OTHER -> 0
Source(n) == CASE n = 5 -> 1 [] n = 6 -> 3 [] n = 7 -> 4 [] OTHER -> 0
\* Source 1 has retained-E authority; source 3 current authority; source 2 has NO copy authority.
AuthorizedSources == {1,3,4}
VARIABLES live, phase, selected, ram, ramParent, eParent, eChild,
          retired, crashed, running, recovered, appended, reused, oldReaderRaw
vars == <<live, phase, selected, ram, ramParent, eParent, eChild,
          retired, crashed, running, recovered, appended, reused, oldReaderRaw>>
Available(n) == n \in live /\ ~(reused /\ n = 2)
NextWord(n) == CASE n = 1 -> 2 [] n = 2 -> 3
                  [] n = 6 /\ appended -> 8 [] OTHER -> 0
PrevWord(n) == CASE n = 3 -> 2 [] n = 2 -> 1 [] n = 8 -> 6 [] OTHER -> 0
ParentEdge(n) == IF n = 4 \/ Fault = "parent-old-edge" THEN 1 ELSE 6
CurrentAnchor == IF Fault = "current-from-E" THEN 5 ELSE 6
SealERebound == selected /\ Fault # "omit-E-seal"
SavedRoots == IF selected THEN <<CurrentAnchor, CurrentAnchor, 7>> ELSE <<1,2,4>>
SavedE == IF SealERebound THEN <<7,5>> ELSE <<4,1>>
RECURSIVE Path(_, _)
Path(n, fuel) == IF n = 0 \/ fuel = 0 THEN {} ELSE {n} \cup Path(NextWord(n), fuel - 1)
RECURSIVE Tail(_, _)
Tail(n, fuel) == IF n = 0 \/ fuel = 0 \/ ~Available(n) THEN 0
                ELSE IF NextWord(n) = 0 THEN n ELSE Tail(NextWord(n), fuel - 1)
RECURSIVE Visible(_, _, _)
Visible(n, s, fuel) == IF n = 0 \/ fuel = 0 \/ ~Available(n) THEN 0
                       ELSE IF Stamp(n) <= s THEN n ELSE Visible(PrevWord(n), s, fuel - 1)
ReadApp(n) == Value(Tail(n, 9))
ReadOld(n) == Value(Visible(Tail(n, 9), 1, 9))
EValue == IF Fault = "E-follows-raw" THEN Value(ParentEdge(eParent)) ELSE Value(eChild)
Admitted == running /\ phase \in {0,5}
ExpectedCurrent == IF appended THEN 40 ELSE 30
Init == /\ live = Old /\ phase = 0 /\ selected = FALSE
        /\ ram = <<1,2>> /\ ramParent = 4 /\ eParent = 4 /\ eChild = 1
        /\ retired = FALSE /\ crashed = FALSE /\ running = TRUE /\ recovered = FALSE
        /\ appended = FALSE /\ reused = FALSE /\ oldReaderRaw = 1
BeginMove == /\ running /\ phase = 0 /\ phase' = 1
             /\ UNCHANGED <<live, selected, ram, ramParent, eParent, eChild,
                            retired, crashed, running, recovered, appended, reused, oldReaderRaw>>
Copy(n) == /\ running /\ phase = 1 /\ n \in Copies /\ n \notin live
           /\ Source(n) \in AuthorizedSources /\ Available(Source(n))
           /\ live' = live \cup {n}
           /\ UNCHANGED <<phase, selected, ram, ramParent, eParent, eChild,
                          retired, crashed, running, recovered, appended, reused, oldReaderRaw>>
Seal == /\ running /\ phase = 1 /\ Copies \subseteq live
        \* One durable selection covers copies, current roots, E rebind, and topology.
        /\ selected' = TRUE /\ phase' = 2
        /\ UNCHANGED <<live, ram, ramParent, eParent, eChild,
                       retired, crashed, running, recovered, appended, reused, oldReaderRaw>>
Install == /\ running /\ phase = 2
           /\ ram' = IF Fault = "omit-RAM-alias" THEN <<CurrentAnchor,2>>
                     ELSE <<CurrentAnchor,CurrentAnchor>>
           /\ ramParent' = 7 /\ eParent' = 7 /\ eChild' = 5 /\ oldReaderRaw' = CurrentAnchor
           /\ phase' = 3
           /\ UNCHANGED <<live, selected, retired, crashed, running, recovered, appended, reused>>
Retire == /\ running /\ ~retired
          /\ IF Fault = "retire-before-seal" THEN phase = 1 /\ Copies \subseteq live
             ELSE selected /\ phase = 3
          /\ live' = live \ Old /\ retired' = TRUE
          /\ UNCHANGED <<phase, selected, ram, ramParent, eParent, eChild,
                         crashed, running, recovered, appended, reused, oldReaderRaw>>
Resume == /\ running /\ phase = 3 /\ phase' = 5
          /\ UNCHANGED <<live, selected, ram, ramParent, eParent, eChild,
                         retired, crashed, running, recovered, appended, reused, oldReaderRaw>>
Append == /\ Admitted /\ selected /\ ~appended
          /\ live' = live \cup {8} /\ appended' = TRUE
          /\ UNCHANGED <<phase, selected, ram, ramParent, eParent, eChild,
                         retired, crashed, running, recovered, reused, oldReaderRaw>>
Reuse == /\ running /\ retired /\ ~reused
         /\ live' = live \cup {2} /\ reused' = TRUE
         \* Reused slot 2 has a different generation: old word 2 remains invalid.
         /\ UNCHANGED <<phase, selected, ram, ramParent, eParent, eChild,
                        retired, crashed, running, recovered, appended, oldReaderRaw>>
Crash == /\ running /\ ~crashed
         /\ crashed' = TRUE /\ running' = FALSE
         /\ UNCHANGED <<live, phase, selected, ram, ramParent, eParent, eChild,
                        retired, recovered, appended, reused, oldReaderRaw>>
Recover == /\ ~running
           /\ ram' = <<SavedRoots[1], SavedRoots[2]>> /\ ramParent' = SavedRoots[3]
           /\ eParent' = SavedE[1] /\ eChild' = SavedE[2]
           /\ oldReaderRaw' = SavedRoots[1]
           /\ running' = TRUE /\ recovered' = TRUE
           /\ phase' = IF selected THEN 5 ELSE 0
           /\ UNCHANGED <<live, selected, retired, crashed, appended, reused>>
Next == BeginMove \/ (\E n \in Copies : Copy(n)) \/ Seal \/ Install \/ Retire \/ Resume
        \/ Append \/ Reuse \/ Crash \/ Recover \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
AppObservations == Admitted =>
                   Available(ramParent) /\ ReadApp(ram[1]) = ExpectedCurrent /\
                   ReadApp(ram[2]) = ExpectedCurrent /\ ReadApp(ParentEdge(ramParent)) = ExpectedCurrent
EObservations == Admitted => Available(eParent) /\ Available(eChild) /\ EValue = 10
SavedAuthorityLive ==
    /\ Available(SavedRoots[3]) /\ Available(SavedE[1]) /\ Available(SavedE[2])
    /\ \A n \in Path(SavedRoots[1],9) \cup Path(SavedRoots[2],9) \cup
                    Path(ParentEdge(SavedRoots[3]),9) : Available(n)
SavedAuthoritySemantics == Value(SavedE[2]) = 10 /\
                          ReadApp(SavedRoots[1]) = ExpectedCurrent /\
                          ReadApp(SavedRoots[2]) = ExpectedCurrent /\
                          ReadApp(ParentEdge(SavedRoots[3])) = ExpectedCurrent
OldSnapshot == KeepOldReader /\ Admitted => ReadOld(oldReaderRaw) = 10
SharedParent == Admitted /\ selected => ramParent = eParent
DetachedE == selected => PrevWord(5) = 0 /\ NextWord(5) = 0 /\ PrevWord(6) = 0
Target == CASE Witness = "shared-parent-different-child" -> Admitted /\ selected /\ retired /\
                 ramParent = eParent /\ ParentEdge(ramParent) = 6 /\ eChild = 5 /\
                 ReadApp(ParentEdge(ramParent)) = 30 /\ EValue = 10
            [] Witness = "retire-recover" -> Admitted /\ recovered /\ retired /\ AppObservations /\ EObservations
            [] Witness = "append-recover-E" -> Admitted /\ recovered /\ retired /\ appended /\ EValue = 10 /\ ExpectedCurrent = 40
            [] Witness = "reuse-normalized-alias" -> Admitted /\ retired /\ reused /\ AppObservations /\ ~Available(2)
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
