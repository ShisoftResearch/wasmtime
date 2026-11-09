------------------------- MODULE RelocationPacking -------------------------
EXTENDS Naturals, Integers, Sequences, FiniteSets, TLC
CONSTANTS GroupSize, MaxCrashes, MaxProcessFailures, ErrorKind, TrackCosts, ScopeSplit, Boundaries, Fault
ASSUME /\ GroupSize \in 1..2 /\ MaxCrashes \in 0..2
       /\ MaxProcessFailures \in 0..1 /\ TrackCosts \in BOOLEAN
       /\ ErrorKind \in {"any","append","lostAck","partial"}
       /\ ScopeSplit \in 1..3 /\ Boundaries \in BOOLEAN
Objects == 1..4
Region(o) == IF o <= ScopeSplit THEN 1 ELSE 2
Chunk(o) == IF o <= 2 THEN 1 ELSE 2
Incarnation(r) == 100 + r
Elems(q) == {q[i] : i \in 1..Len(q)}
Members(q) == {f.object : f \in Elems(q)}
Empty == <<>>
OldAlias == <<0,0>>
Bad(f) == Fault = f
PermitError(kind) == ErrorKind = "any" \/ ErrorKind = kind
\* Cost counters are observational ghosts, never transition guards.
\* Safety cases erase only this history; dedicated cost cases retain it.
Bump(value, amount) == IF TrackCosts THEN value + amount ELSE value
VARIABLE s
vars == <<s>>
Facts == UNION {Elems(g.frames) : g \in Elems(s.groups)}
VisibleFacts == UNION {Elems(g.frames) : g \in Elems(s.visible)}
Committed == {f.object : f \in VisibleFacts}
HeldObjects == IF s.raw = "held" THEN {s.object} ELSE {}
Todo == Objects \ (Committed \cup Members(s.pending) \cup HeldObjects)
NextObject == CHOOSE o \in Todo : \A p \in Todo : o <= p
Frame(o) == [object |-> o, serial |-> o, region |-> Region(o),
  incarnation |-> Incarnation(Region(o)), epoch |-> 1,
  expected |-> OldAlias, replacement |-> <<o, s.round>>,
  srcProof |-> TRUE, dstProof |-> TRUE]
Scope(f) == <<f.region, f.incarnation, f.epoch>>
SameScope(f,q) == IF Len(q) = 0 THEN TRUE ELSE Scope(f) = Scope(q[1])
Uniform(q) == /\ Len(q) > 0
  /\ (\A i \in 1..Len(q) : Scope(q[i]) = Scope(q[1]))
  /\ (\A i,j \in 1..Len(q) : i < j => q[i].serial < q[j].serial)
Wire(q) == [format |-> "GCRL2", frames |-> q, bytes |-> 264 * Len(q),
  sequence |-> q[1].serial, region |-> q[1].region,
  incarnation |-> q[1].incarnation, epoch |-> q[1].epoch,
  dataFenced |-> s.dataOK, entryFenced |-> s.entryOK]
Strict(g) == IF Len(g.frames) = 0 THEN FALSE ELSE
  /\ g.format = "GCRL2" /\ Uniform(g.frames)
  /\ g.bytes = 264 * Len(g.frames) /\ g.bytes % 264 = 0
  /\ g.sequence = g.frames[1].serial
  /\ <<g.region,g.incarnation,g.epoch>> = Scope(g.frames[1])
Proofs(q) == \A f \in Elems(q) :
  /\ s.alias[f.object] = f.expected
  /\ f.srcProof /\ f.dstProof /\ f.replacement \in s.copies
  /\ f.region = Region(f.object)
  /\ f.incarnation = Incarnation(f.region) /\ f.epoch = 1
FlushNeeded == \/ Len(s.pending) = GroupSize
  \/ s.boundary # "none" \/ (Todo = {} /\ s.raw = "idle")
  \/ (s.raw = "held" /\ ~SameScope(Frame(s.object),s.pending))
Init == s = [mode |-> "scan", raw |-> "idle", object |-> 0,
  pending |-> Empty, pub |-> "idle", install |-> 1,
  alias |-> [o \in Objects |-> OldAlias], old |-> {1,2}, copies |-> {},
  allocated |-> {}, groups |-> Empty, visible |-> Empty, replayFacts |-> {},
  requiredFacts |-> {}, dirtySeen |-> FALSE, stabilizationSeen |-> FALSE,
  stabilizeProbes |-> 0, stabilizeFences |-> 0,
  crashes |-> 0, processFailures |-> 0, round |-> 0,
  appendErrorSeen |-> FALSE, poisoned |-> FALSE, lossSeen |-> FALSE,
  errorSeen |-> FALSE, replaySeen |-> FALSE, open |-> FALSE,
  boundary |-> "none", checkedBoundaries |-> {}, requested |-> {},
  badDrain |-> FALSE, dataOK |-> FALSE, entryOK |-> FALSE,
  rawReserveFences |-> 0, rawCopyFences |-> 0, rawFinishFences |-> 0,
  rawFinished |-> 0, wrappers |-> 0, lps |-> 0,
  dataFences |-> 0, entryFences |-> 0, countFences |-> 0]
ValidateSource == /\ s.mode = "work" /\ s.pub = "idle"
  /\ s.raw = "idle" /\ s.boundary = "none" /\ Todo # {}
  /\ Len(s.pending) < GroupSize
  /\ s' = [s EXCEPT !.object = NextObject, !.raw = "validated"]
Reserve == /\ s.mode = "work" /\ s.pub = "idle" /\ s.raw = "validated"
  /\ s' = [s EXCEPT !.raw = "reserved",
    !.rawReserveFences = Bump(@, IF Region(s.object) \in s.allocated THEN 1 ELSE 2),
    !.allocated = @ \cup {Region(s.object)}]
Copy == /\ s.mode = "work" /\ s.raw = "reserved"
  /\ s' = [s EXCEPT !.raw = "copied", !.rawCopyFences = Bump(@,1)]
Readback == /\ s.mode = "work" /\ s.raw = "copied"
  /\ s' = [s EXCEPT !.raw = "verified"]
FinishRaw == /\ s.mode = "work" /\ s.raw = "verified"
  /\ s' = [s EXCEPT !.raw = "held", !.rawFinishFences = Bump(@,1),
    !.rawFinished = Bump(@,1), !.copies = @ \cup {<<s.object,s.round>>}]
Buffer == /\ s.mode = "work" /\ s.pub = "idle" /\ s.raw = "held"
  /\ Len(s.pending) < GroupSize
  /\ SameScope(Frame(s.object),s.pending)
  /\ s' = [s EXCEPT !.pending = Append(@,Frame(s.object)), !.raw = "idle"]
CheckAll == /\ s.mode = "work" /\ s.pub = "idle"
  /\ s.raw \in {"idle","held"} /\ Len(s.pending) > 0 /\ FlushNeeded
  /\ Uniform(s.pending) /\ Proofs(s.pending)
  /\ s' = [s EXCEPT !.pub = "checked", !.dataOK = FALSE, !.entryOK = FALSE]
AppendData == /\ s.mode = "work" /\ s.pub = "checked"
  /\ s' = [s EXCEPT !.pub = "dataWritten", !.wrappers = Bump(@,1)]
FenceData == /\ s.mode = "work" /\ s.pub = "dataWritten"
  /\ s' = [s EXCEPT !.pub = "dataFenced", !.dataOK = TRUE,
    !.dataFences = Bump(@,1)]
AppendLP == /\ s.mode = "work"
  /\ (s.pub = "dataFenced" \/ (Bad("publishBeforeData") /\ s.pub = "dataWritten"))
  /\ s' = [s EXCEPT !.pub = "entryWritten", !.lps = Bump(@,1)]
FenceEntry == /\ s.mode = "work" /\ s.pub = "entryWritten"
  /\ s' = [s EXCEPT !.pub = "entryFenced", !.entryOK = TRUE,
    !.entryFences = Bump(@,1)]
WriteCount == /\ s.mode = "work" /\ s.pub = "entryFenced"
  /\ s' = [s EXCEPT !.pub = "countWritten", !.visible = Append(@,Wire(s.pending))]
FenceCount == /\ s.mode = "work" /\ s.pub = "countWritten"
  /\ s' = [s EXCEPT !.pub = "durable", !.groups = Append(@,Wire(s.pending)),
    !.countFences = Bump(@,1)]
Ack == /\ s.mode = "work" /\ s.pub = "durable"
  /\ s' = [s EXCEPT !.pub = "install", !.install = 1]
LoseAck == /\ PermitError("lostAck") /\ s.mode = "work" /\ s.pub = "durable" /\ ~s.lossSeen
  /\ s.processFailures < MaxProcessFailures
  /\ s' = [s EXCEPT !.mode = "poison", !.poisoned = TRUE, !.lossSeen = TRUE,
    !.processFailures = @ + 1]
InstallOne == /\ s.mode = "work" /\ s.pub = "install"
  /\ s.install <= Len(s.pending)
  /\ LET f == s.pending[s.install] IN
    s' = [s EXCEPT !.alias[f.object] = f.replacement, !.install = @ + 1,
      !.requiredFacts = @ \cup {f}]
PartialError == /\ PermitError("partial") /\ s.mode = "work" /\ s.pub = "install"
  /\ s.install > 1 /\ s.install <= Len(s.pending) /\ ~s.errorSeen
  /\ s.processFailures < MaxProcessFailures
  /\ s' = [s EXCEPT !.mode = "poison", !.poisoned = TRUE, !.errorSeen = TRUE,
    !.processFailures = @ + 1]
Drain == /\ s.mode = "work" /\ s.pub = "install"
  /\ s.install > Len(s.pending)
  /\ s' = [s EXCEPT !.pending = Empty, !.pub = "idle"]
RequestBoundary == /\ Boundaries /\ s.mode = "work" /\ s.pub = "idle"
  /\ s.raw \in {"idle","held"} /\ s.boundary = "none"
  /\ \E b \in {"controlFinalCheck","cleanerRetire","controlReuse","cleanerReleaseCaches"} \ s.requested :
    s' = [s EXCEPT !.boundary = b, !.requested = @ \cup {b}]
PassBoundary == /\ s.mode = "work" /\ s.boundary # "none"
  /\ s.pending = Empty /\ s.raw = "idle" /\ s.pub = "idle"
  /\ s' = [s EXCEPT !.checkedBoundaries = @ \cup {s.boundary}, !.boundary = "none"]
Retire == /\ s.mode = "work" /\ s.pub = "idle"
  /\ \E c \in s.old :
    /\ (s.pending = Empty /\ s.raw = "idle")
        \/ Bad("prematureFree") \/ Bad("retireWithPending")
    /\ (\A o \in Objects : Chunk(o) = c => s.alias[o] # OldAlias)
        \/ Bad("prematureFree")
    /\ s' = [s EXCEPT !.old = @ \ {c},
      !.badDrain = @ \/ s.pending # Empty \/ s.raw # "idle"]
Done == /\ s.mode = "work" /\ s.pub = "idle" /\ s.raw = "idle"
  /\ s.pending = Empty /\ Committed = Objects /\ s.boundary = "none"
  /\ s.old = {}
  /\ s' = [s EXCEPT !.mode = "done", !.open = TRUE]
\* A process error retains mapped bytes. Only power loss may discard them.
Crash == /\ s.crashes < MaxCrashes /\ s.mode # "done"
  \* The dirty-accept negative chooses power loss AFTER a source reclaim.
  /\ (~Bad("acceptDirtyWithoutStabilization") \/ s.old # {1,2})
  /\ \E survivors \in SUBSET (Elems(s.visible) \ Elems(s.groups)) :
    LET durableAfter == SelectSeq(s.visible,
          LAMBDA g : g \in (Elems(s.groups) \cup survivors)) IN
    s' = [s EXCEPT !.crashes = @ + 1, !.round = @ + 1,
      !.mode = "scan", !.open = FALSE,
      !.groups = durableAfter, !.visible = durableAfter,
      !.pending = Empty, !.raw = "idle", !.object = 0, !.pub = "idle",
      !.alias = [o \in Objects |-> OldAlias], !.replayFacts = {},
      !.boundary = "none"]
AppendError == /\ PermitError("append") /\ s.mode = "work" /\ ~s.appendErrorSeen
  /\ s.processFailures < MaxProcessFailures
  /\ s.pub \in {"dataWritten","dataFenced","entryWritten","entryFenced","countWritten"}
  /\ s' = [s EXCEPT !.mode = "poison", !.poisoned = TRUE,
    !.appendErrorSeen = TRUE, !.pub = "idle", !.processFailures = @ + 1]
BeginReplay == /\ s.mode = "poison"
  /\ s' = [s EXCEPT !.mode = "scan", !.round = @ + 1, !.open = FALSE,
    !.pending = Empty, !.raw = "idle", !.object = 0, !.pub = "idle",
    !.alias = [o \in Objects |-> OldAlias], !.replayFacts = {}, !.boundary = "none"]
\* Scan sees mapped counts, including counts whose final fence failed.
Scan == /\ s.mode = "scan"
  /\ s' = [s EXCEPT !.mode = "stabilize",
    !.dirtySeen = @ \/ Elems(s.visible) # Elems(s.groups),
    !.replayFacts = IF Bad("recoverPrefix")
       THEN {g.frames[1] : g \in Elems(s.visible)} ELSE VisibleFacts]
\* Acknowledged log-prefix flush + fence for every observed physical region.
\* This is a capture/recovery obligation, never a per-copy fence change.
StabilizeObserved == /\ s.mode = "stabilize"
  /\ s' = [s EXCEPT !.mode = "replay", !.groups = s.visible,
    !.stabilizeProbes = Bump(@,1),
    !.stabilizeFences = Bump(@,Cardinality({g.region : g \in Elems(s.visible)})),
    !.stabilizationSeen = @ \/ Elems(s.visible) # Elems(s.groups)]
AcceptDirtyWithoutStabilization ==
  /\ Bad("acceptDirtyWithoutStabilization") /\ s.mode = "stabilize"
  /\ Elems(s.visible) # Elems(s.groups)
  /\ s' = [s EXCEPT !.mode = "replay"]
Replay == /\ s.mode = "replay"
  /\ s' = [s EXCEPT !.mode = "work", !.poisoned = FALSE, !.replaySeen = TRUE,
    !.requiredFacts = @ \cup s.replayFacts,
    !.alias = [o \in Objects |-> IF o \in {f.object : f \in s.replayFacts}
      THEN (CHOOSE f \in s.replayFacts : f.object = o).replacement ELSE OldAlias]]
PrematureAlias == /\ Bad("prematureAlias") /\ s.mode = "work"
  /\ Len(s.pending) > 0 /\ s.pub \in {"idle","checked","dataWritten"}
  /\ s' = [s EXCEPT !.alias[s.pending[1].object] = s.pending[1].replacement]
ContinueAfterLoss == /\ Bad("continueAfterAckLoss") /\ s.mode = "poison"
  /\ s.lossSeen
  /\ s' = [s EXCEPT !.mode = "work"]
Next == ValidateSource \/ Reserve \/ Copy \/ Readback \/ FinishRaw \/ Buffer
  \/ CheckAll \/ AppendData \/ FenceData \/ AppendLP \/ FenceEntry \/ WriteCount
  \/ FenceCount \/ Ack \/ LoseAck \/ InstallOne \/ PartialError \/ Drain
  \/ RequestBoundary \/ PassBoundary \/ Retire \/ Done \/ Crash
  \/ AppendError \/ BeginReplay \/ Scan \/ StabilizeObserved
  \/ AcceptDirtyWithoutStabilization \/ Replay \/ PrematureAlias \/ ContinueAfterLoss
Spec == Init /\ [][Next]_vars
CodecSpec == Init /\ [][UNCHANGED vars]_vars
TypeOK == /\ s.mode \in {"work","poison","scan","stabilize","replay","done"}
  /\ s.raw \in {"idle","validated","reserved","copied","verified","held"}
  /\ s.pub \in {"idle","checked","dataWritten","dataFenced","entryWritten",
                 "entryFenced","countWritten","durable","install"}
  /\ s.old \subseteq {1,2} /\ s.crashes \in 0..MaxCrashes
  /\ s.processFailures \in 0..MaxProcessFailures
  /\ DOMAIN s.alias = Objects /\ Len(s.pending) <= GroupSize
  /\ s.rawFinishFences = s.rawFinished
WholeGroups == \A g \in Elems(s.visible) : Strict(g)
NoFenceWeakening == \A g \in Elems(s.visible) : g.dataFenced /\ g.entryFenced
FinishedBeforePublication == \A f \in VisibleFacts : f.replacement \in s.copies
SourceRecoverable == \A o \in Objects :
  Chunk(o) \in s.old \/ \E f \in Facts : f.object = o /\ f.replacement \in s.copies
NoUncertifiedAlias == \A o \in Objects : s.alias[o] = OldAlias \/
  \E f \in Facts : f.object = o /\ s.alias[o] = f.replacement
FullGroupRecovery == s.mode \in {"stabilize","replay"} => s.replayFacts = VisibleFacts
RecoveryFactsDurable == s.mode = "replay" => s.replayFacts \subseteq Facts
VisibleContainsDurable == Elems(s.groups) \subseteq Elems(s.visible)
NoLostFact == s.requiredFacts \subseteq VisibleFacts
ProcessFailureBudget == s.processFailures =
  (IF s.appendErrorSeen THEN 1 ELSE 0) +
  (IF s.lossSeen THEN 1 ELSE 0) + (IF s.errorSeen THEN 1 ELSE 0)
DrainBeforeRetire == ~s.badDrain
ReplayBeforeResume == s.poisoned => /\ ~s.open
  /\ s.mode \in {"poison","scan","stabilize","replay"}
OpenOnlyInstalled == s.open => /\ Committed = Objects
  /\ \A o \in Objects : s.alias[o] # OldAlias
PendingUniform == s.pending = Empty \/ Uniform(s.pending)
PendingFinished == \A f \in Elems(s.pending) : f.replacement \in s.copies
NoDuplicateFacts == \A i,j \in 1..Len(s.visible) : i # j =>
  Members(s.visible[i].frames) \cap Members(s.visible[j].frames) = {}
CodecRejectsMalformed ==
  LET a == IF ScopeSplit = 1 THEN 2 ELSE 1
      q == <<Frame(a),Frame(a+1)>>
      g == Wire(q)
      malformed == {
        [g EXCEPT !.frames = Empty, !.bytes = 0],
        [g EXCEPT !.bytes = @ - 1],
        [g EXCEPT !.bytes = @ + 1],
        [g EXCEPT !.bytes = 264],
        [g EXCEPT !.sequence = @ + 1],
        [g EXCEPT !.format = "GCRL1"],
        [g EXCEPT !.frames = <<q[2],q[1]>>],
        [g EXCEPT !.frames = <<q[1],q[1]>>],
        [g EXCEPT !.frames[2].region = 3],
        [g EXCEPT !.frames[2].incarnation = 999],
        [g EXCEPT !.frames[2].epoch = 2]}
  IN Strict(g) /\ (\A b \in malformed : ~Strict(b))
CodecAcceptsBeyondTarget ==
  LET q == [i \in 1..249 |-> [Frame(1) EXCEPT !.serial = i]]
  IN Strict(Wire(q)) /\ Wire(q).bytes + 40 > 65536
NeverDone == s.mode # "done"
NeverScopeHeld == ~(s.raw = "held" /\ Len(s.pending) > 0
  /\ ~SameScope(Frame(s.object),s.pending))
NeverLostAckRecovered == ~(s.mode = "done" /\ s.lossSeen /\ s.replaySeen)
NeverPartialRecovered == ~(s.mode = "done" /\ s.errorSeen /\ s.replaySeen)
NeverAppendErrorRecovered == ~(s.mode = "done" /\ s.appendErrorSeen /\ s.replaySeen)
NeverLostAckCrashRecovered == ~(s.mode = "done" /\ s.lossSeen /\ s.crashes = 1)
NeverPartialCrashRecovered == ~(s.mode = "done" /\ s.errorSeen /\ s.crashes = 1)
NeverAppendErrorCrashRecovered == ~(s.mode = "done" /\ s.appendErrorSeen /\ s.crashes = 1)
NeverDirtyStabilizedRecovered == ~(s.mode = "done" /\ s.dirtySeen
  /\ s.stabilizationSeen /\ s.crashes > 0)
NeverDirtyVisible == ~(s.mode = "stabilize" /\ Elems(s.visible) # Elems(s.groups))
NeverOrphanRecovered == ~(s.mode = "done" /\ s.crashes > 0
  /\ s.copies \ {f.replacement : f \in Facts} # {})
NeverAllBoundaries == ~(s.mode = "done" /\ Cardinality(s.checkedBoundaries) = 4)
NeverCrashRecovered == ~(s.mode = "done" /\ s.crashes = MaxCrashes /\ MaxCrashes > 0)
NeverExactCost == ~(TrackCosts /\ s.mode = "done" /\ s.crashes = 0
  /\ ~s.lossSeen /\ ~s.errorSeen /\ ~s.appendErrorSeen /\ s.requested = {}
  /\ s.wrappers = (IF GroupSize = 1 THEN 4 ELSE 2)
  /\ s.lps = s.wrappers /\ s.dataFences = s.wrappers
  /\ s.entryFences = s.wrappers /\ s.countFences = s.wrappers
  /\ s.stabilizeProbes = 1 /\ s.stabilizeFences = 0
  /\ s.rawReserveFences = 6 /\ s.rawCopyFences = 4 /\ s.rawFinishFences = 4)
=============================================================================
