----------------------------- MODULE Metadata -----------------------------
\* Two-span fixed extent, two descriptor units per span, atomic first8 gate.
\* Identity values are abstract tokens (0 is valid fresh identity, NOT count=0).
\* Retirement/release authorization is a premise, not derived from GC records.
\* Persist may occur before any flush; fences wait for the exact target image.
\* Latest-value persistence suffices here because each same-word overwrite is
\* separated by a completed gate barrier; stale-request suppression is checked
\* separately by Concurrency. This is not the production repair validator.
EXTENDS Integers, FiniteSets, TLC
CONSTANTS Fault, InitiallyRetired, MaxCrashes
VARIABLE s
vars == <<s>>
Blocks == {1,2}
Parts == {"gate","ownerStart","count"}
Keys == (Blocks \X Parts) \cup {<<0,"header">>}
\* Gate = <<state,generation>>; body values abstract complete identities.
Free(g) == <<0,g>>
Active(g) == <<1,g>>
Retired(g) == <<3,g>>
Old == IF InitiallyRetired THEN 1 ELSE -1
New == IF InitiallyRetired THEN 2 ELSE 0
Initial == [k \in Keys |-> IF k = <<0,"header">> THEN Old
 ELSE IF k[2] = "gate" THEN IF InitiallyRetired THEN Retired(1) ELSE Free(0)
 ELSE Old]
Init == s = [v |-> Initial, d |-> Initial,
 pc |-> IF InitiallyRetired THEN "invalidate" ELSE "header",
 done |-> {}, crashes |-> 0, published |-> FALSE, recovered |-> FALSE, repairedFree |-> FALSE]
\* Old Retired extents have ALREADY passed retirement authorization.
\* Free(next-generation) must become durable across the whole extent before
\* header or body overwrite, including spontaneous writeback before CLWB.
Invalidate(b) == /\ s.pc = "invalidate" /\ b \notin s.done
 /\ s' = [s EXCEPT !.v[<<b,"gate">>] =
       Free(IF Fault = "lostGeneration" THEN Old ELSE New), !.done = @ \cup {b}]
InvalidationFence == /\ s.pc = "invalidate" /\ s.done = Blocks
 /\ (Fault = "skipFreeFence" \/
       \A b \in Blocks: s.d[<<b,"gate">>] = s.v[<<b,"gate">>])
 /\ s' = [s EXCEPT !.pc = "header", !.done = {}]
Header == /\ s.pc = "header"
 /\ s' = [s EXCEPT !.v[<<0,"header">>] = New, !.pc = "headerFence"]
HeaderFence == /\ s.pc = "headerFence" /\ s.d[<<0,"header">>] = New
 /\ s' = [s EXCEPT !.pc = "body"]
Body(b) == /\ s.pc = "body" /\ b \notin s.done
 /\ s' = [s EXCEPT !.v[<<b,"ownerStart">>] = New,
      !.v[<<b,"count">>] = New, !.done = @ \cup {b}]
BodyFence == /\ s.pc = "body" /\ s.done = Blocks
 /\ (Fault = "skipBodyFence" \/ \A b \in Blocks:
    s.d[<<b,"ownerStart">>] = New /\ s.d[<<b,"count">>] = New)
 /\ s' = [s EXCEPT !.pc = "activate", !.done = {}]
Activate(b) == /\ s.pc = "activate" /\ b \notin s.done
 /\ s' = [s EXCEPT !.v[<<b,"gate">>] = Active(New), !.done = @ \cup {b}]
Publish == /\ s.pc = "activate" /\ s.done = Blocks
 /\ (Fault = "skipPublishFence" \/ \A b \in Blocks: s.d[<<b,"gate">>] = Active(New))
 /\ s' = [s EXCEPT !.published = TRUE, !.pc = "published"]
\* Abstract separately established authority to release references before free.
Release == /\ s.pc = "published"
 /\ s' = [s EXCEPT !.published = FALSE, !.pc = "free", !.done = {}]
FreeBlock(b) == /\ s.pc = "free" /\ b \notin s.done
 /\ s' = [s EXCEPT !.v[<<b,"gate">>] = Free(New),
      !.v[<<b,"ownerStart">>] = IF Fault = "clearBodyOnFree" THEN -1 ELSE @,
      !.v[<<b,"count">>] = IF Fault = "clearBodyOnFree" THEN -1 ELSE @,
      !.done = @ \cup {b}]
\* Each transition persists exactly one aligned eight-byte unit. Includes
\* eviction without flush, arbitrary word/entry order and mid-fence cuts.
Persist(k) == /\ s.v[k] # s.d[k]
 /\ s' = [s EXCEPT !.d[k] = s.v[k]]
Crash == /\ s.crashes < MaxCrashes
 /\ s' = [s EXCEPT !.v = s.d, !.pc = "recover", !.done = {},
                   !.crashes = @+1, !.recovered = FALSE]
\* Recovery completes an interrupted authorized Retired->Free conversion.
\* It does NOT infer authority to free Active or published metadata.
HasFree == \E b \in Blocks: s.d[<<b,"gate">>] = Free(New)
HasRetired == \E b \in Blocks: s.d[<<b,"gate">>] = Retired(Old)
RepairFree(b) == /\ s.pc = "recover" /\ InitiallyRetired
 /\ HasFree /\ HasRetired /\ s.v[<<b,"gate">>] = Retired(Old)
 /\ s' = [s EXCEPT !.v[<<b,"gate">>] = Free(New), !.repairedFree = TRUE]
\* Existing framed-allocation repair can fill an Active/Free extent only
\* after checking the matching empty header and exact generation.
HasActive == \E b \in Blocks: s.d[<<b,"gate">>] = Active(New)
RepairActive(b) == /\ s.pc = "recover" /\ HasActive /\ HasFree
 /\ s.d[<<0,"header">>] = New
 /\ s.pc # "free"
 /\ s.v[<<b,"gate">>] = Free(New)
 /\ s' = [s EXCEPT !.v[<<b,"gate">>] = Active(New)]
Recover == /\ s.pc = "recover" /\ s.v = s.d
 /\ ~(InitiallyRetired /\ HasFree /\ HasRetired)
 /\ ~(HasActive /\ HasFree)
 /\ s' = [s EXCEPT !.recovered = TRUE, !.pc = "done"]
Next == (\E b \in Blocks: Invalidate(b) \/ Body(b) \/ Activate(b)
                   \/ FreeBlock(b) \/ RepairFree(b) \/ RepairActive(b))
 \/ InvalidationFence \/ Header \/ HeaderFence \/ BodyFence \/ Publish
 \/ Release \/ (\E k \in Keys: Persist(k)) \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
Identity == \A b \in Blocks:
 LET g == s.d[<<b,"gate">>] IN
 g[1] # 0 => /\ s.d[<<b,"ownerStart">>] = g[2]
              /\ s.d[<<b,"count">>] = g[2]
ActiveHeader == \A b \in Blocks:
 s.d[<<b,"gate">>][1] = 1 => s.d[<<0,"header">>] = s.d[<<b,"gate">>][2]
Publication == s.published => \A b \in Blocks: s.d[<<b,"gate">>] = Active(New)
FreeGeneration == InitiallyRetired => \A b \in Blocks:
 s.d[<<b,"gate">>][1] = 0 => s.d[<<b,"gate">>][2] = New
\* Strict old Free decoder rejects staged bodies; proposed decode ignores them.
FreeDecode == Fault # "strictFreeDecode" \/ (\A b \in Blocks:
 s.d[<<b,"gate">>][1] = 0 => s.d[<<b,"ownerStart">>] = Old /\ s.d[<<b,"count">>] = Old)
NoPublishWitness == ~s.published
NoRepeatWitness == ~(s.recovered /\ s.crashes = 2 /\ s.repairedFree)
=============================================================================
