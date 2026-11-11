--------------------------- MODULE RootDedup ---------------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS High, MaxLen, Mode, Failure, Fault, Goal
VARIABLE s
vars == <<s>>
Raw == {0,2,4,6,High+2,High+6}
Inputs == UNION {[1..n -> Raw] : n \in 0..MaxLen}
Key(h) == IF Fault="Truncated" THEN h % High ELSE h
(* Zero is not an object. 6 may become an internal alias to an already-rooted
   A when normalization allocates its canonical handle. This is not a new root.
   High+2 denotes C despite sharing low bits with A; High+6 aliases A. *)
Identity(h) == CASE h=2 -> "A" [] h=4 -> "B" [] h=High+2 -> "C"
                 [] h=High+6 -> "A" [] OTHER -> "None"
Init == /\ s \in [input: Inputs, frozen: Inputs, i: {1}, base: {{}}, opt: {{}},
                 seen: {{}}, successful: {{}}, counts: {[h \in Raw |-> 0]},
                 skipped: {0}, calls: {0}, failures: {0}, retry: {FALSE},
                 failed: {{}}, alias: {FALSE}]
        /\ s.frozen=s.input
Step == /\ s.i<=Len(s.input)
        /\ \E ok \in (IF Failure="Stable" THEN {TRUE} ELSE BOOLEAN):
           LET h==s.input[s.i]
               ident==IF Fault="Mutation" /\ h=2 /\ s.counts[h]>0 THEN "C"
                      ELSE IF h=6 /\ "A" \in s.base THEN "A" ELSE Identity(h)
               result==IF ok THEN ident ELSE "None"
               skip==Key(h) \in s.seen \/ (Fault="SkipDistinct" /\ h=4)
               good==result#"None"
           IN s'=[s EXCEPT !.i=@+1,
                 !.base=IF good THEN @ \cup {result} ELSE @,
                 !.opt=IF good /\ ~skip THEN @ \cup {result} ELSE @,
                 !.seen=IF ~skip /\ (Mode="All" \/ good)
                        THEN @ \cup {Key(h)} ELSE @,
                 !.successful=IF good THEN @ \cup {h} ELSE @,
                 !.counts[h]=@+1,
                 !.skipped=IF skip THEN @+1 ELSE @,
                 !.calls=IF skip THEN @ ELSE @+1,
                 !.failures=IF ~ok /\ ~skip THEN @+1 ELSE @,
                 !.retry=@ \/ (good /\ ~skip /\ h \in s.failed),
                 !.failed=IF ~good /\ ~skip THEN @ \cup {h} ELSE @,
                 !.alias=@ \/ (h=6 /\ good)]
Spec == Init /\ [][Step]_vars
Coverage == s.base=s.opt
ExactSuccessfulBits == Mode#"Success" \/ Fault#"None" \/ s.seen=s.successful
FrozenSlots == s.input=s.frozen
Done == s.i>Len(s.input)
Witness == CASE Goal="Reduced" -> Done /\ s.skipped>0 /\ s.calls<Len(s.input)
             [] Goal="Retry" -> Done /\ s.retry /\ s.failures>0
             [] Goal="Distinct" -> Done /\ {2,High+2} \subseteq s.seen
             [] Goal="Ignored" -> Done /\ Len(s.input)>0 /\ s.base={} /\ s.calls=Len(s.input)
             [] Goal="Alias" -> Done /\ s.alias
             [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
