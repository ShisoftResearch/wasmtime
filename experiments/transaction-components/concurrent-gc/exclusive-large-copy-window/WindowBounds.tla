----------------------------- MODULE WindowBounds -----------------------------
EXTENDS Integers, TLC
CONSTANTS Window, Increment, Page
VARIABLES remainder, increment, offset, done, work, after, expanded
vars == <<remainder, increment, offset, done, work, after, expanded>>
Init == /\ remainder \in 0..(Window - 1)
        /\ increment \in {1, Increment}
        /\ offset \in {0, 1, Page - 1}
        /\ done = FALSE /\ work = 0 /\ after = remainder /\ expanded = 0
Step == /\ ~done
        /\ work' = IF remainder + increment >= Window THEN Window ELSE 0
        /\ after' = remainder + increment - work'
        /\ expanded' = IF work' = 0 THEN 0
                       ELSE ((offset + work' + Page - 1) \div Page) * Page
        /\ done' = TRUE
        /\ UNCHANGED <<remainder, increment, offset>>
Next == Step \/ (done /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
LogicalBound == done => work <= Window /\ after < Window /\ after >= 0
TransientBound == remainder + increment < Window + Increment
ExpandedBound == done => expanded <= Window + Page
WitnessCrossing == ~(done /\ remainder = Window - 1 /\ increment = Increment /\
                    work = Window /\ after = Increment - 1)
WitnessExpanded == ~(done /\ work = Window /\ expanded > Window)
WitnessTransient == ~(done /\ remainder + increment > Window)
=============================================================================
