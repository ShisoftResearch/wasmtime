--------------------------- MODULE DirectOffsets ---------------------------
EXTENDS Naturals, Integers, FiniteSets, Sequences, TLC

CONSTANTS Fault, Identifiable, Rewriteable
ASSUME /\ Fault \in {"None", "SkipEdge", "SkipDurable", "SkipE", "SkipTx",
                     "SkipWasm", "SkipHost", "MissE", "MissWasm", "MissHost",
                     "EarlyReclaim", "EarlyResume", "TornPublish", "IgnoreCapability"}
       /\ Identifiable \in BOOLEAN /\ Rewriteable \in BOOLEAN

(* Pointer values are storage offsets, with 0 = null. Logical identity is used
   ONLY by ghostId and invariants, never for reads, tracing, recovery or guards.
   Old offsets 1..6 are an immutable initial segment. All later durable writes
   append ONE record at offset Base + Len(log) + 1. No runtime object table. *)
Old == 1..6
Base == 100
Offsets == Old \cup (101..109)
Fields == 1..2
PSlots == 1..3                  \* durable root, its alias, retained E root
RSlots == {"Tx", "Wasm", "Host"}
OldEdges == [o \in Old |-> CASE o = 1 -> <<2, 2>>
                              [] o = 2 -> <<1, 2>>
                              [] o = 6 -> <<6, 0>>
                              [] OTHER -> <<1, 0>>]
OldRoots == <<1, 1, 3>>
OldRam == [s \in RSlots |-> CASE s = "Tx" -> 1
                                [] s = "Wasm" -> 4 [] OTHER -> 5]
Live == 1..5                    \* verification expectation, NOT trace input
CanMove == Identifiable /\ Rewriteable
NullRefs == <<0, 0>>
Record(k, n, v, e) == [kind |-> k, key |-> n, ptr |-> v, refs |-> e]

VARIABLES phase, stopped, todo, seen, move, log, ram, oldPresent, ghostId, event
vars == <<phase, stopped, todo, seen, move, log, ram, oldPresent, ghostId, event>>
EmptyMap == [o \in {} |-> 0]
ObjectIndices == {i \in 1..Len(log) : log[i].kind = "object"}
NewPhysical == {Base + i : i \in ObjectIndices}
Physical == (IF oldPresent THEN Old ELSE {}) \cup NewPhysical
HasFooter == \E i \in 1..Len(log) : log[i].kind = "commit"
RootIndices(r) == {i \in 1..Len(log) : log[i].kind = "root" /\ log[i].key = r}
RootFromLog(r) == IF RootIndices(r) = {} THEN OldRoots[r]
                 ELSE log[CHOOSE i \in RootIndices(r) : TRUE].ptr
PreparedRoots == [r \in PSlots |-> RootFromLog(r)]
SelectedRoots == IF HasFooter \/ Fault = "TornPublish"
                 THEN PreparedRoots ELSE OldRoots
Edges(p) == IF p \in Old THEN OldEdges[p] ELSE log[p - Base].refs
Targets(e) == {e[f] : f \in Fields} \ {0}
Rename(p) == IF p \in DOMAIN move THEN move[p] ELSE p
OmitP(r) == (Fault = "SkipDurable" /\ r = 1) \/ (Fault = "SkipE" /\ r = 3)
OmitR(s) == (Fault = "SkipTx" /\ s = "Tx") \/
            (Fault = "SkipWasm" /\ s = "Wasm") \/
            (Fault = "SkipHost" /\ s = "Host")
Enumerated == {OldRoots[r] : r \in PSlots \ (IF Fault = "MissE" THEN {3} ELSE {})}
              \cup {OldRam[s] : s \in RSlots \ (
                     IF Fault = "MissWasm" THEN {"Wasm"}
                     ELSE IF Fault = "MissHost" THEN {"Host"} ELSE {})}

Init == /\ phase = "Running" /\ stopped = FALSE /\ todo = {} /\ seen = {}
        /\ move = EmptyMap /\ log = <<>> /\ ram = OldRam /\ oldPresent = TRUE
        /\ ghostId = [p \in Offsets |-> IF p \in Old THEN p ELSE 0]
        /\ event = "Init"

Pause == /\ phase = "Running" /\ phase' = "Paused" /\ stopped' = TRUE
         /\ event' = "Safepoint"
         /\ UNCHANGED <<todo, seen, move, log, ram, oldPresent, ghostId>>
Begin == /\ phase = "Paused" /\ (CanMove \/ Fault = "IgnoreCapability")
         /\ phase' = "Discover" /\ todo' = Enumerated /\ event' = "Enumerate"
         /\ UNCHANGED <<stopped, seen, move, log, ram, oldPresent, ghostId>>
Fallback == /\ phase = "Paused" /\ ~CanMove /\ Fault # "IgnoreCapability"
            /\ phase' = "Fallback" /\ stopped' = FALSE /\ event' = "PinNonmoving"
            /\ UNCHANGED <<todo, seen, move, log, ram, oldPresent, ghostId>>
Discover == /\ phase = "Discover" /\ todo # {}
            /\ \E o \in todo :
                 /\ seen' = seen \cup {o}
                 /\ todo' = (todo \cup Targets(Edges(o))) \ (seen \cup {o})
            /\ event' = "TraceOne"
            /\ UNCHANGED <<phase, stopped, move, log, ram, oldPresent, ghostId>>
Close == /\ phase = "Discover" /\ todo = {} /\ phase' = "Assign"
         /\ event' = "ClosedGraph"
         /\ UNCHANGED <<stopped, todo, seen, move, log, ram, oldPresent, ghostId>>
Assign == /\ phase = "Assign" /\ DOMAIN move # seen
          /\ \E o \in seen \ DOMAIN move :
               /\ move' = move @@ (o :> (Base + Cardinality(DOMAIN move) + 1))
               /\ ghostId' = [ghostId EXCEPT ![Base + Cardinality(DOMAIN move) + 1] = o]
          /\ event' = "AssignOffset"
          /\ UNCHANGED <<phase, stopped, todo, seen, log, ram, oldPresent>>
StartCopy == /\ phase = "Assign" /\ DOMAIN move = seen /\ phase' = "Copy"
             /\ event' = "AllOffsetsReserved"
             /\ UNCHANGED <<stopped, todo, seen, move, log, ram, oldPresent, ghostId>>
Copy == /\ phase = "Copy" /\ Len(log) < Cardinality(seen)
        /\ LET p == Base + Len(log) + 1
               o == CHOOSE x \in DOMAIN move : move[x] = p
               refs == [f \in Fields |-> IF Fault = "SkipEdge" /\ o = 1 /\ f = 1
                                         THEN Edges(o)[f] ELSE Rename(Edges(o)[f])]
           IN log' = Append(log, Record("object", 0, 0, refs))
        /\ event' = "AppendRewrittenObject"
        /\ UNCHANGED <<phase, stopped, todo, seen, move, ram, oldPresent, ghostId>>
StartRoots == /\ phase = "Copy" /\ Len(log) = Cardinality(seen)
              /\ phase' = "RootLog" /\ event' = "ObjectsDurable"
              /\ UNCHANGED <<stopped, todo, seen, move, log, ram, oldPresent, ghostId>>
AppendRoot == /\ phase = "RootLog" /\ Len(log) < Cardinality(seen) + 3
              /\ LET r == Len(log) - Cardinality(seen) + 1
                     p == IF OmitP(r) THEN OldRoots[r] ELSE Rename(OldRoots[r])
                 IN log' = Append(log, Record("root", r, p, NullRefs))
              /\ event' = "AppendRootDescriptorEntry"
              /\ UNCHANGED <<phase, stopped, todo, seen, move, ram, oldPresent, ghostId>>
Publish == /\ phase = "RootLog" /\ Len(log) = Cardinality(seen) + 3
           (* One accepted footer selects the ENTIRE preceding descriptor.
              A torn/unaccepted footer is modeled by crashing before this step. *)
           /\ log' = Append(log, Record("commit", 0, 0, NullRefs))
           /\ phase' = "Published" /\ event' = "PublishCompleteRootSet"
           /\ UNCHANGED <<stopped, todo, seen, move, ram, oldPresent, ghostId>>
RewriteRam == /\ phase = "Published"
              /\ ram' = [s \in RSlots |-> IF OmitR(s) THEN ram[s] ELSE Rename(ram[s])]
              /\ phase' = "RamReady" /\ event' = "RewriteAllRamSlots"
              /\ UNCHANGED <<stopped, todo, seen, move, log, oldPresent, ghostId>>
Reclaim == /\ oldPresent
           /\ (phase = "RamReady" \/ (Fault = "EarlyReclaim" /\ phase = "Copy"))
           /\ oldPresent' = FALSE /\ phase' = "Reclaimed" /\ event' = "ReclaimOldSegment"
           /\ UNCHANGED <<stopped, todo, seen, move, log, ram, ghostId>>
Resume == /\ (phase = "Reclaimed" \/ (Fault = "EarlyResume" /\ phase = "Published"))
          /\ stopped' = FALSE /\ phase' = "Done" /\ move' = EmptyMap
          /\ todo' = {} /\ seen' = {}
          /\ event' = "DiscardMapAndResume"
          /\ UNCHANGED <<log, ram, oldPresent, ghostId>>
Crash == /\ phase \notin {"Crashed", "Recovered", "Fallback"}
         /\ phase' = "Crashed" /\ stopped' = TRUE /\ move' = EmptyMap
         /\ todo' = {} /\ seen' = {} /\ ram' = [s \in RSlots |-> 0]
         /\ event' = "CrashLoseRam"
         /\ UNCHANGED <<log, oldPresent, ghostId>>
Recover == /\ phase = "Crashed" /\ phase' = "Recovered" /\ event' = "RecoverSelectedRoots"
           (* SelectedRoots uses only durable log/initial baseline, never move
              or ghostId. A scan to recognize the footer is recovery-only. *)
           /\ UNCHANGED <<stopped, todo, seen, move, log, ram, oldPresent, ghostId>>

Next == Pause \/ Begin \/ Fallback \/ Discover \/ Close \/ Assign \/ StartCopy \/
        Copy \/ StartRoots \/ AppendRoot \/ Publish \/ RewriteRam \/ Reclaim \/
        Resume \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars

TypeOK == /\ phase \in {"Running", "Paused", "Discover", "Assign", "Copy", "RootLog",
                        "Published", "RamReady", "Reclaimed", "Done", "Crashed",
                        "Recovered", "Fallback"}
          /\ stopped \in BOOLEAN /\ oldPresent \in BOOLEAN
          /\ todo \subseteq Old /\ seen \subseteq Old /\ DOMAIN move \subseteq Old
          /\ move \in [DOMAIN move -> 101..105]
          /\ ram \in [RSlots -> Offsets \cup {0}]
          /\ ghostId \in [Offsets -> Old \cup {0}]
          /\ Len(log) <= 9
          /\ \A i \in 1..Len(log) : log[i] \in
               [kind : {"object", "root", "commit"}, key : 0..3,
                ptr : Offsets \cup {0}, refs : [Fields -> Offsets \cup {0}]]
MovingRequiresCapability == phase \in {"Discover", "Assign", "Copy", "RootLog",
                                       "Published", "RamReady", "Reclaimed", "Done"}
                            => CanMove
MutatorsStopped == phase \in {"Discover", "Assign", "Copy", "RootLog", "Published",
                              "RamReady", "Reclaimed"} => stopped
SequentialLayout == /\ ObjectIndices = 1..Cardinality(ObjectIndices)
                    /\ \A i \in 1..Len(log) :
                          /\ (log[i].kind = "root" =>
                                i = Cardinality(ObjectIndices) + log[i].key)
                          /\ (log[i].kind = "commit" =>
                                i = Cardinality(ObjectIndices) + 4 /\ i = Len(log))
UniqueCopies == \A p, q \in NewPhysical : ghostId[p] = ghostId[q] => p = q
ReclaimAfterPublication == ~oldPresent => HasFooter
OldSelectionBeforePublication == ~HasFooter => SelectedRoots = OldRoots
PublicationComplete == HasFooter =>
                        /\ {SelectedRoots[r] : r \in PSlots} \subseteq NewPhysical
                        /\ {ghostId[p] : p \in NewPhysical} = Live
RewrittenEdgesClosed == HasFooter =>
                         \A p \in NewPhysical : Targets(Edges(p)) \subseteq NewPhysical
SelectedRootsAvailable == {SelectedRoots[r] : r \in PSlots} \subseteq Physical
RootIdentity == \A r \in PSlots : ghostId[SelectedRoots[r]] = OldRoots[r]
CopyIdentity == \A p \in NewPhysical :
                  /\ ghostId[p] \in Live
                  /\ \A f \in Fields :
                       IF Edges(p)[f] = 0 THEN OldEdges[ghostId[p]][f] = 0
                       ELSE ghostId[Edges(p)[f]] = OldEdges[ghostId[p]][f]
RamRewritten == phase \in {"RamReady", "Reclaimed", "Done"} =>
                 /\ {ram[s] : s \in RSlots} \subseteq NewPhysical
                 /\ \A s \in RSlots : ghostId[ram[s]] = OldRam[s]
RamUsable == ~stopped => /\ {ram[s] : s \in RSlots} \subseteq Physical
                        /\ \A s \in RSlots : ghostId[ram[s]] = OldRam[s]
PinnedFallback == phase = "Fallback" => /\ log = <<>> /\ oldPresent
                                        /\ ram = OldRam /\ move = EmptyMap
TemporaryStateDiscarded == phase \in {"Done", "Crashed", "Recovered", "Fallback"} =>
                             /\ move = EmptyMap /\ todo = {} /\ seen = {}

(* Negated reachability checks: violation is the expected witness. *)
NoCompletedMove == ~(phase = "Done" /\ ~oldPresent /\ HasFooter /\ move = EmptyMap)
NoUnpublishedRecovery == ~(phase = "Recovered" /\ ~HasFooter /\ Len(log) > 5)
NoPublishedRecovery == ~(phase = "Recovered" /\ HasFooter)
NoRetiredRecovery == ~(phase = "Recovered" /\ HasFooter /\ ~oldPresent)
NoFallback == ~(phase = "Fallback")
=============================================================================
