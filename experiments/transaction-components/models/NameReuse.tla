----------------------------- MODULE NameReuse -----------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS Scheme, Fault
ASSUME Scheme \in {"Monotonic", "Generation"}
ASSUME Fault \in {"None", "ReuseIndex", "WrapGeneration", "Witness"}

VARIABLES lifetime, liveName, retired, firstName, location, reusedSlot, event
vars == <<lifetime, liveName, retired, firstName, location, reusedSlot, event>>

(* One slot can be reused with a generation; monotonic names instead use a new
   index. Two generation values are supported, then allocation must refuse.
   Retired is ghost history checked by invariants, never an allocation guard.
   A stale name is not a registered live root or a permission to resurrect. *)
Empty == [slot |-> 3, gen |-> 3]

Name(n) == IF Scheme = "Monotonic"
             THEN [slot |-> IF Fault = "ReuseIndex" THEN 0 ELSE n, gen |-> 0]
             ELSE [slot |-> 0, gen |-> IF Fault = "WrapGeneration" THEN n % 2 ELSE n]

Init == /\ lifetime = 0 /\ liveName = Empty /\ retired = {}
        /\ firstName = Empty /\ location = 0 /\ reusedSlot = FALSE
        /\ event = "Init"

Allocate == /\ liveName = Empty /\ lifetime < 3
            /\ (Scheme = "Monotonic" \/ lifetime < 2 \/ Fault = "WrapGeneration")
            /\ liveName' = Name(lifetime)
            /\ firstName' = IF firstName = Empty THEN liveName' ELSE firstName
            /\ lifetime' = lifetime + 1 /\ location' = 0
            /\ reusedSlot' = (reusedSlot \/ (Scheme = "Generation" /\ lifetime > 0))
            /\ event' = "Allocate" /\ UNCHANGED retired

Retire == /\ liveName # Empty
          /\ retired' = retired \cup {liveName}
          /\ liveName' = Empty /\ event' = "Retire"
          /\ UNCHANGED <<lifetime, firstName, location, reusedSlot>>

Move == /\ liveName # Empty /\ location = 0
        /\ location' = 1 /\ event' = "Move"
        /\ UNCHANGED <<lifetime, liveName, retired, firstName, reusedSlot>>

Next == Allocate \/ Retire \/ Move
Spec == Init /\ [][Next]_vars

Names == [slot : 0..2, gen : 0..2]
TypeOK == /\ lifetime \in 0..3 /\ liveName \in Names \cup {Empty}
          /\ retired \subseteq Names /\ firstName \in Names \cup {Empty}
          /\ location \in 0..1 /\ reusedSlot \in BOOLEAN
FreshName == liveName = Empty \/ liveName \notin retired
NoQualifiedSlotReuse == ~reusedSlot
=============================================================================
