---------------------------- MODULE SourceProof ----------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS Fault, InitialGeneration, CorruptMember, LeaseSpan, DurableTail
Blocks == 1..2
Touched == {1,2}
FrameEnd == 12
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "observe", lease |-> FALSE, reused |-> FALSE,
    generation |-> [b \in Blocks |-> IF b=2 /\ CorruptMember THEN 2 ELSE InitialGeneration],
    observed |-> [b \in Blocks |-> 0], proof |-> FALSE,
    reads |-> <<>>, rejected |-> FALSE]
SpanValid == LeaseSpan = 2 /\ Touched \subseteq 1..LeaseSpan
GenerationValid(g) == \A b \in Touched : g[b] = 1
ExtentValid == FrameEnd <= DurableTail
Observe == /\ s.phase = "observe"
    /\ s' = [s EXCEPT !.observed = s.generation, !.phase = "pin"]
Pin == /\ s.phase = "pin"
    /\ s' = [s EXCEPT !.lease = TRUE, !.phase = "authenticate"]
NativeValid == GenerationValid(s.generation) /\ SpanValid /\ ExtentValid
CheckedValid ==
    /\ (IF Fault = "BeforePin" THEN GenerationValid(s.observed)
        ELSE IF Fault = "HeadOnly" THEN s.generation[1]=1
        ELSE GenerationValid(s.generation))
    /\ (Fault = "IgnoreSpan" \/ SpanValid)
    /\ (Fault = "CapacityTail" \/ ExtentValid)
Authenticate == /\ s.phase = "authenticate" /\ s.lease /\ CheckedValid
    /\ s' = [s EXCEPT !.proof = TRUE, !.phase = "copy"]
Reject == /\ s.phase = "authenticate" /\ ~CheckedValid
    /\ s' = [s EXCEPT !.rejected = TRUE, !.phase = "done", !.lease = FALSE]
Copy == /\ s.phase = "copy" /\ s.lease /\ s.proof
    /\ s' = [s EXCEPT !.reads = Append(@,[valid |-> NativeValid,
             retained |-> s.lease /\ SpanValid]), !.phase = "release"]
Release == /\ s.phase = "release"
    /\ s' = [s EXCEPT !.lease = FALSE, !.phase = "done"]
(* Overapproximate the physical registry boundary: retirement consults its
   lease registry, independently of the outer user/GC admission protocol. The
   requested raw reference remains generation 1 at the exact same address. *)
Reuse == /\ ~s.reused /\ ~s.lease
    /\ s' = [s EXCEPT !.generation = [b \in Blocks |-> 2], !.reused = TRUE]
Next == Observe \/ Pin \/ Authenticate \/ Reject \/ Copy \/ Release \/ Reuse
Spec == Init /\ [][Next]_vars
CopiesAuthenticated == \A i \in 1..Len(s.reads) : s.reads[i].valid
CopiesProtected == \A i \in 1..Len(s.reads) : s.reads[i].retained
NoCopyWitness == Len(s.reads)=0
NoReuseRejectWitness == ~(s.reused /\ s.rejected)
NoSpanRejectWitness == ~(LeaseSpan=1 /\ s.rejected)
NoCorruptMemberRejectWitness == ~(CorruptMember /\ s.rejected)
=============================================================================
