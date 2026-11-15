-------------------------- MODULE SegmentRetention --------------------------
(* Bounded model of the IMPLEMENTED direct-offset mutator segment, as changed by
   commit 04a7acaabd: (1) a cooperative poll may keep the admitted segment and
   its receiver frames after revalidating collective admission in place, and
   (2) an MVCC root's physical word and a raw word's identity may be served from
   a live segment's authenticated frame instead of a fresh leased resolution.

   Storage: three record slots, each with a nonwrapping block generation. A slot
   is fresh (never or no longer holding a record), current (an object's newest
   committed version) or old (a superseded version, still readable by snapshots).
   A writer publishes a new version of an object into a fresh slot. GC reuse is
   the only action that changes a generation; it mirrors region_runtime.rs:
   begin GC needs zero user permits; a retirement intent needs GC active, durable
   GC pending, no retained-graph phase and zero permits (lock_source_maintenance);
   the intent is then retired (generation+1, slot fresh) or left quarantined.

   The mutator holds at most one segment permit. Frames record the slot's
   generation and owner at resolution. Admission is the fast flag published under
   gc_state: open iff no GC is active and either no durable GC is pending or the
   retained graph is in its open trace phase. Its separate close/publish ordering
   and Acquire/Release memory behaviour are not modelled; each action is atomic.
   Writers use transient permits inside one atomic Publish step.

   Frame memo (commit after 13434b84db): resolution facts may also be carried
   from one segment to a LATER segment through a descriptor-level memo tagged
   with the collective generation. The generation is read under gc_state with
   each segment's admission and bumped (saturating) by every admission closure.
   A segment may adopt a memo frame only when the memo's generation equals its
   own and is not saturated. Memo frames hold no permit and survive Release. *)
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, Retain, Target
VARIABLE s
vars == <<s>>
Objects == 1..2
Slots == 1..3
MaxGen == 3
MaxCgen == 3
Bump(c) == IF c < MaxCgen THEN c + 1 ELSE c
(* Which admission closures advance the collective generation. *)
Bumps(kind) == CASE Fault = "MemoNoBump" -> FALSE
                 [] Fault = "MemoBumpGcOnly" -> kind = "gc"
                 [] OTHER -> TRUE
NextCgen(kind) == IF Bumps(kind) THEN Bump(s.cgen) ELSE s.cgen
NoFrame == [gen |-> 0, obj |-> 0]
Open == ~s.gcActive /\ (~s.pending \/ s.retains)
Permits == IF s.seg THEN 1 ELSE 0
Budget == s.steps < 9
Step == s.steps + 1

Init == s = [
    state |-> [sl \in Slots |-> IF sl = 3 THEN "fresh" ELSE "current"],
    owner |-> [sl \in Slots |-> IF sl = 3 THEN 0 ELSE sl],
    gen |-> [sl \in Slots |-> 1],
    cur |-> [o \in Objects |-> o],
    gcActive |-> FALSE, pending |-> FALSE, retains |-> FALSE, intents |-> {},
    seg |-> FALSE, cache |-> [sl \in Slots |-> NoFrame], pc |-> 0,
    cgen |-> 0, segGen |-> 0, mgen |-> 0,
    memo |-> [sl \in Slots |-> NoFrame], carried |-> {},
    steps |-> 0, publishes |-> 0,
    \* Safety monitors: observe transitions, never enable them.
    memorySafe |-> TRUE, identitySafe |-> TRUE, rootSafe |-> TRUE,
    admittedAccess |-> TRUE, pollParity |-> TRUE,
    \* Reachability monitors for witnesses.
    retainedPoll |-> FALSE, warmAfterRetain |-> FALSE, reused |-> FALSE,
    readAfterReuse |-> FALSE, rootHitMoved |-> FALSE, closedFallback |-> FALSE,
    rootFallback |-> FALSE, carriedHit |-> FALSE, carriedHitAfterReuse |-> FALSE]

ClearCache == [sl \in Slots |-> NoFrame]

(* ---------------- mutator ---------------- *)
(* begin_user_transaction_region + begin_collective: refuses outstanding intents. *)
Begin == /\ ~s.seg /\ Budget /\ Open /\ s.intents = {}
    /\ s' = [s EXCEPT !.seg = TRUE, !.steps = Step, !.segGen = s.cgen,
        !.carried = {sl \in Slots : s.memo[sl] # NoFrame}]
(* Cold resolution under the segment: authenticates the slot's current generation. *)
Resolve(sl) == /\ s.seg /\ Budget /\ Open /\ s.state[sl] # "fresh"
    /\ s' = [s EXCEPT !.cache[sl] = [gen |-> s.gen[sl], obj |-> s.owner[sl]],
        !.steps = Step]
(* frame_facts export / certificate fill: publish a segment frame to the memo,
   first resetting a memo of an older generation. An older segment never
   writes into a newer memo. *)
MemoPut(sl) == /\ s.seg /\ Budget /\ s.cache[sl] # NoFrame /\ s.segGen >= s.mgen
    /\ s.memo[sl] # s.cache[sl]
    /\ LET base == IF s.segGen > s.mgen THEN [x \in Slots |-> NoFrame] ELSE s.memo
       IN s' = [s EXCEPT !.mgen = s.segGen, !.memo = [base EXCEPT ![sl] = s.cache[sl]],
           !.carried = IF s.segGen > s.mgen THEN {} ELSE @ \ {sl}, !.steps = Step]
(* resolve's memo_frame: adopt a same-generation frame instead of Resolve. *)
MemoHit(sl) == /\ s.seg /\ Budget /\ Open /\ s.cache[sl] = NoFrame
    /\ s.memo[sl] # NoFrame
    /\ (Fault = "MemoIgnoresGen" \/ (s.mgen = s.segGen /\ s.segGen # MaxCgen))
    /\ s' = [s EXCEPT !.cache[sl] = s.memo[sl], !.steps = Step,
        !.carriedHit = @ \/ sl \in s.carried,
        !.carriedHitAfterReuse = @ \/ (sl \in s.carried /\ s.reused)]
(* Warm read, split so admission can change between check and byte access. *)
CheckRead(sl) == /\ s.seg /\ s.pc = 0 /\ Budget /\ s.cache[sl].gen # 0
    /\ (Open \/ Fault = "NoReadCheck")
    /\ s' = [s EXCEPT !.pc = sl, !.steps = Step,
        !.admittedAccess = @ /\ Open,
        !.warmAfterRetain = @ \/ s.retainedPoll]
(* validate_user_admission_fast failure: clear every frame, then drop the permit. *)
RejectRead(sl) == /\ s.seg /\ s.pc = 0 /\ s.cache[sl].gen # 0 /\ ~Open
    /\ Fault # "NoReadCheck"
    /\ s' = [s EXCEPT !.cache = ClearCache, !.seg = FALSE]
Load == /\ s.pc # 0
    /\ LET sl == s.pc
           ok == s.cache[sl].gen = s.gen[sl] /\ s.state[sl] # "fresh"
       IN s' = [s EXCEPT !.pc = 0,
           !.memorySafe = @ /\ ok,
           !.identitySafe = @ /\ (~ok \/ s.cache[sl].obj = s.owner[sl]),
           !.readAfterReuse = @ \/ (ok /\ s.reused)]
(* cached_direct_reference_for_record: key is the object's CURRENT record slot;
   the hit returns that frame's word only if the frame names the same object.
   The slow path would compute <<cur[o], gen[cur[o]]>> at this moment. *)
RootMatchesSomeFrame(o) == \E x \in Slots : s.cache[x].obj = o
RootHit(o) == /\ s.seg /\ Budget /\ Open
    /\ (Fault # "MatchObjectOnly" \/ RootMatchesSomeFrame(o))
    /\ LET sl == IF Fault = "MatchObjectOnly"
                 THEN CHOOSE x \in Slots : s.cache[x].obj = o
                 ELSE s.cur[o]
       IN /\ s.cache[sl].gen # 0
          /\ (s.cache[sl].obj = o \/ Fault = "SkipRootIdentity")
          /\ s' = [s EXCEPT !.steps = Step,
              !.rootSafe = @ /\ sl = s.cur[o] /\ s.cache[sl].gen = s.gen[s.cur[o]]
                             /\ s.owner[sl] = o,
              !.admittedAccess = @ /\ Open,
              !.rootHitMoved = @ \/ s.cur[o] # o]
(* A miss falls back to the leased resolution, which reads the current slot. *)
RootMiss(o) == /\ s.seg /\ Budget /\ Open
    /\ s.cache[s.cur[o]].gen = 0
    /\ s.state[s.cur[o]] # "fresh"
    /\ (Fault # "MatchObjectOnly" \/ ~RootMatchesSomeFrame(o))
    /\ s' = [s EXCEPT !.steps = Step,
        !.cache[s.cur[o]] = [gen |-> s.gen[s.cur[o]], obj |-> o],
        !.rootFallback = TRUE]
(* Release at a handoff, host boundary or transaction end: frames first. *)
Release == /\ s.seg /\ s.pc = 0
    /\ s' = [s EXCEPT !.seg = FALSE,
        !.cache = IF Fault = "ReleaseBeforeClear" THEN @ ELSE ClearCache]
(* transaction_mutator_poll. With Retain, revalidate in place and keep; else the
   unchanged handoff (release now; a later Begin is the resume). *)
PollKeep == /\ s.seg /\ s.pc = 0 /\ Budget /\ Retain
    /\ (Fault = "RetainUnchecked" \/ (Open /\ s.intents = {}))
    /\ s' = [s EXCEPT !.steps = Step, !.retainedPoll = TRUE,
        !.pollParity = @ /\ Open]
PollHandoff == /\ s.seg /\ s.pc = 0 /\ Budget
    /\ (~Retain \/ (Fault # "RetainUnchecked" /\ ~(Open /\ s.intents = {})))
    /\ s' = [s EXCEPT !.steps = Step, !.seg = FALSE, !.cache = ClearCache,
        !.closedFallback = @ \/ (Retain /\ ~Open)]

(* ---------------- other threads ---------------- *)
Publish(o) == /\ Open /\ s.publishes < 2
    /\ \E sl \in Slots :
        /\ s.state[sl] = "fresh"
        /\ s' = [s EXCEPT !.state[sl] = "current", !.owner[sl] = o,
            !.state[s.cur[o]] = "old", !.cur[o] = sl,
            !.publishes = @ + 1]
SetPending(b) == /\ s.pending # b
    /\ s' = [s EXCEPT !.pending = b, !.retains = IF b THEN @ ELSE FALSE,
        !.cgen = NextCgen("latch")]
BeginGC == /\ ~s.gcActive /\ (Permits = 0 \/ Fault = "GcIgnoresPermit")
    /\ s' = [s EXCEPT !.gcActive = TRUE, !.cgen = NextCgen("gc")]
EndGC == /\ s.gcActive /\ s' = [s EXCEPT !.gcActive = FALSE]
OpenTrace == /\ s.gcActive /\ s.pending /\ ~s.retains /\ Permits = 0
    /\ s' = [s EXCEPT !.gcActive = FALSE, !.retains = TRUE, !.cgen = NextCgen("trace")]
FinishTrace == /\ s.retains /\ Permits = 0
    /\ s' = [s EXCEPT !.retains = FALSE, !.cgen = NextCgen("trace")]
InstallIntent(sl) == /\ s.gcActive /\ s.pending /\ ~s.retains
    /\ (Permits = 0 \/ Fault = "GcIgnoresPermit")
    /\ s.state[sl] = "old" /\ sl \notin s.intents
    /\ s' = [s EXCEPT !.intents = @ \cup {sl}]
(* Reuse changes generation; a failed retirement leaves the intent quarantined. *)
RetireReuse(sl) == /\ sl \in s.intents /\ s.gcActive /\ s.gen[sl] < MaxGen
    /\ s' = [s EXCEPT !.intents = @ \ {sl}, !.state[sl] = "fresh",
        !.owner[sl] = 0, !.gen[sl] = @ + 1, !.reused = TRUE]

Next == Begin \/ Load \/ Release \/ PollKeep \/ PollHandoff
    \/ (\E sl \in Slots : Resolve(sl) \/ CheckRead(sl) \/ RejectRead(sl)
            \/ MemoPut(sl) \/ MemoHit(sl)
            \/ InstallIntent(sl) \/ RetireReuse(sl))
    \/ (\E o \in Objects : RootHit(o) \/ RootMiss(o) \/ Publish(o))
    \/ SetPending(TRUE) \/ SetPending(FALSE)
    \/ BeginGC \/ EndGC \/ OpenTrace \/ FinishTrace
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.state \in [Slots -> {"fresh", "current", "old"}]
    /\ s.gen \in [Slots -> 1..MaxGen] /\ s.cur \in [Objects -> Slots]
    /\ s.cache \in [Slots -> [gen : 0..MaxGen, obj : 0..2]]
    /\ s.intents \subseteq Slots /\ s.pc \in 0..3
    /\ s.memo \in [Slots -> [gen : 0..MaxGen, obj : 0..2]]
    /\ {s.cgen, s.segGen, s.mgen} \subseteq 0..MaxCgen /\ s.carried \subseteq Slots
(* Safety *)
SegmentExcludesGC == s.seg => ~s.gcActive
NoFactsWithoutSegment == ~s.seg => \A sl \in Slots : s.cache[sl] = NoFrame
ReadMemorySafe == s.memorySafe
ReadIdentityCorrect == s.identitySafe
RootMatchesSlowPath == s.rootSafe
AccessOnlyWhileAdmitted == s.admittedAccess
PollKeepsOnlyAdmitted == s.pollParity
(* A memo of the live generation never names a reused slot generation. *)
MemoCurrentIsValid == s.mgen = s.cgen /\ s.cgen # MaxCgen =>
    \A sl \in Slots : s.memo[sl] # NoFrame =>
        s.memo[sl].gen = s.gen[sl] /\ s.memo[sl].obj = s.owner[sl]
(* Reachability witnesses: deliberately false *)
NoRetainedWarmRead == ~s.warmAfterRetain
NoReadAfterReuse == ~s.readAfterReuse
NoMovedRootHit == ~s.rootHitMoved
NoClosedPollFallback == ~(s.closedFallback /\ s.reused)
NoRootFallback == ~s.rootFallback
NoCarriedMemoHit == ~s.carriedHit
NoCarriedHitAfterReuse == ~s.carriedHitAfterReuse
=============================================================================
