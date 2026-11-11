-------------------------- MODULE VolatileSweep --------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANT Fault
VARIABLES occupied, generation, disabled, bodies, slots, aliases, cursor,
          phase, stale, capacity, reused, kept, failedCell
vars == <<occupied, generation, disabled, bodies, slots, aliases, cursor,
          phase, stale, capacity, reused, kept, failedCell>>
Cells == 1..3
Objects == 1..2
Owner(i) == IF i = 3 THEN 1 ELSE i
Handle(i,g) == [cell |-> i, gen |-> g]
Init == /\ occupied = Cells /\ generation \in [Cells -> 1..2]
        /\ disabled = {} /\ bodies \in SUBSET Cells /\ slots = [o \in Objects |-> Handle(o,generation[o])]
        /\ aliases = Objects /\ cursor = 1 /\ phase = "ready"
        /\ stale = {} /\ capacity = 3 /\ reused = FALSE
        /\ kept \in SUBSET Objects /\ failedCell = 0
Current(i) == \E o \in DOMAIN slots: slots[o] = Handle(i,generation[i])
Clear == /\ phase = "ready"
         /\ slots' = [o \in kept |-> slots[o]] /\ aliases' = aliases \cap kept
         /\ phase' = "sweep"
         /\ UNCHANGED <<occupied, generation, disabled, bodies, cursor, stale,
                         capacity, reused, kept, failedCell>>
Step == /\ phase = "sweep" /\ cursor \in Cells
        /\ LET remove == cursor \in occupied /\ (~Current(cursor) \/ Fault = "free-current")
           IN /\ occupied' = IF remove THEN occupied \ {cursor} ELSE occupied
              /\ bodies' = IF remove THEN bodies \ {cursor} ELSE bodies
              /\ generation' = IF remove /\ generation[cursor] < 2
                               THEN [generation EXCEPT ![cursor] = @+1] ELSE generation
              /\ disabled' = IF remove /\ generation[cursor] = 2
                             THEN disabled \cup {cursor} ELSE disabled
              /\ stale' = IF remove THEN stale \cup {Handle(cursor,generation[cursor])} ELSE stale
        /\ cursor' = cursor+1
        /\ UNCHANGED <<slots, aliases, phase, capacity, reused, kept, failedCell>>
RejectFree == /\ phase = "sweep" /\ cursor \in bodies /\ ~Current(cursor)
              /\ phase' = "failed" /\ failedCell' = cursor
              /\ occupied' = IF Fault = "remove-before-free" THEN occupied \ {cursor} ELSE occupied
              /\ UNCHANGED <<generation, disabled, bodies, slots, aliases, cursor,
                              stale, capacity, reused, kept>>
Retry == /\ phase = "failed" /\ phase' = "sweep" /\ cursor' = 1
         /\ UNCHANGED <<occupied, generation, disabled, bodies, slots, aliases,
                         stale, capacity, reused, kept, failedCell>>
Finish == /\ phase = "sweep" /\ cursor = 4 /\ phase' = "complete"
          /\ capacity' = IF bodies = {} \/ Fault = "reset-live" THEN 0 ELSE capacity
          /\ UNCHANGED <<occupied, generation, disabled, bodies, slots, aliases,
                          cursor, stale, reused, kept, failedCell>>
Reuse == /\ phase = "complete" /\ ~reused /\ reused' = TRUE
         /\ \E i \in Cells \ (occupied \cup disabled):
             /\ occupied' = occupied \cup {i}
             /\ generation' = IF Fault = "reuse-aba" THEN [generation EXCEPT ![i] = 1] ELSE generation
         /\ UNCHANGED <<disabled, bodies, slots, aliases, cursor, phase,
                         stale, capacity, kept, failedCell>>
Relocate == /\ phase = "complete" /\ Fault = "move-current" /\ kept # {}
            /\ \E o \in kept:
                /\ generation' = [generation EXCEPT ![o] = IF @ = 1 THEN 2 ELSE 1]
                /\ slots' = [slots EXCEPT ![o] = Handle(o,generation'[o])]
            /\ UNCHANGED <<occupied, disabled, bodies, aliases, cursor, phase,
                            stale, capacity, reused, kept, failedCell>>
Next == Clear \/ Step \/ RejectFree \/ Retry \/ Finish \/ Reuse \/ Relocate
Spec == Init /\ [][Next]_vars
CurrentAlive == \A o \in DOMAIN slots:
                   /\ slots[o].cell \in occupied
                   /\ slots[o].gen = generation[slots[o].cell]
                   /\ Owner(slots[o].cell) = o
BodiesCharged == bodies \subseteq occupied
EmptyArena == capacity = 0 => bodies = {}
StaleRejected == \A h \in stale: h.cell \notin occupied \/ generation[h.cell] # h.gen
AliasesLive == aliases = DOMAIN slots
\* Kept handles must remain exactly the original generation, recorded by the
\* initial slots rather than reassigned by a moving pass.
StableSpec == Spec /\ (\A o \in kept: generation[o] = 1)
StableSurvivors == \A o \in kept: slots[o] = Handle(o,1)
NoFailedPrefixWitness == ~(phase = "failed" /\ cursor > 1 /\ occupied # Cells)
=============================================================================
