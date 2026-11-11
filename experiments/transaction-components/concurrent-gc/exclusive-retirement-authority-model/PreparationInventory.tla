---------------------- MODULE PreparationInventory ----------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Blocks, Fault
VARIABLE s
vars == <<s>>
Slots == 1..Blocks
Kinds == {"Free", "Retired", "Log", "Data", "Bad"}
Valid(im) == \A b \in Slots : im[b] # "Bad"
\* Abstract full physical inventory projection, not the log-only bootstrap.
Scan(im) == [logs |-> {b \in Slots : im[b] = "Log"},
             bodies |-> {b \in Slots : im[b] = "Data"}]
Empty == [logs |-> {}, bodies |-> {}]
Init == /\ s \in [phase : {"Select"}, image : [Slots -> Kinds],
                   protected : SUBSET Slots, cached : {Empty},
                   scope : {1,2}, observedScope : {1,2},
                   legacy : {Empty}, reused : {Empty},
                   legacyOK : {FALSE}, reusedOK : {FALSE},
                   mutated : {FALSE}]
        /\ s.observedScope = s.scope
Select == /\ s.phase = "Select"
  /\ s' = [s EXCEPT !.phase = IF Valid(s.image) THEN "Dependencies" ELSE "Rejected",
       !.cached = IF Valid(s.image) THEN Scan(s.image) ELSE Empty]
\* Actual synchronous uncovered dependency scan and resident probes are reads.
Dependencies == /\ s.phase = "Dependencies"
  /\ s' = [s EXCEPT !.phase = "Residents"]
Residents == /\ s.phase = "Residents"
  /\ s' = [s EXCEPT !.phase = "Candidates"]
\* These faults violate the narrowly audited same-call interval. They explain
\* why this result does not license cross-poll reuse or projected inventories.
Mutate(b,k) == /\ Fault = "WriteBetween" /\ s.phase = "Residents"
  /\ ~s.mutated /\ b \in Slots /\ k \in {"Data", "Bad"}
  /\ s.image[b] \in {"Free", "Retired"}
  /\ s' = [s EXCEPT !.image[b] = k, !.mutated = TRUE]
WrongScope == /\ Fault = "WrongScope" /\ s.phase = "Residents" /\ ~s.mutated
  /\ s' = [s EXCEPT !.observedScope = 3-s.scope, !.mutated = TRUE]
Candidates == /\ s.phase = "Candidates"
  /\ LET reused == IF Fault = "LogOnly" THEN [s.cached EXCEPT !.bodies = {}]
                   ELSE IF Fault = "WrongScope" /\ s.observedScope # s.scope
                        THEN Empty ELSE s.cached
         legacy == Scan(s.image)
         legacyOK == Valid(s.image) /\ s.observedScope = s.scope /\ legacy = s.cached
         reusedOK == IF Fault = "WrongScope" THEN TRUE
                     ELSE s.observedScope = s.scope
     IN s' = [s EXCEPT !.phase = "Done", !.legacyOK = legacyOK,
          !.reusedOK = reusedOK,
          !.legacy = [logs |-> legacy.logs \ s.protected,
                       bodies |-> legacy.bodies \ s.protected],
          !.reused = [logs |-> reused.logs \ s.protected,
                       bodies |-> reused.bodies \ s.protected]]
Next == Select \/ Dependencies \/ Residents \/ Candidates \/ WrongScope
     \/ (\E b \in Slots, k \in Kinds : Mutate(b,k))
Spec == Init /\ [][Next]_vars
Equivalent == s.phase = "Done" =>
              /\ s.legacyOK = s.reusedOK
              /\ (s.legacyOK => s.legacy = s.reused)
NoUsefulReuse == ~(s.phase = "Done" /\ s.reusedOK /\
                   s.reused.logs # {} /\ s.reused.bodies # {})
NoInitialReject == s.phase # "Rejected"
=============================================================================
