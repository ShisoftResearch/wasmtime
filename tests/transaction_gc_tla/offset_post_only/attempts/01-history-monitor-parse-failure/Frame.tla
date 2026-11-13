----------------------------- MODULE Frame -----------------------------
EXTENDS Naturals, TLC
CONSTANTS Fault, Foreign, Boundary, Operation, EncodedIdentity
VARIABLE s
vars == <<s>>
InitialBinding == [guard |-> 1, source |-> 1, nonce |-> 1]
ForeignBinding == IF Foreign \in {"guard", "source", "nonce"}
                  THEN [InitialBinding EXCEPT ![Foreign] = 2] ELSE InitialBinding
Identity(source, raw, generation) == source * 100 + raw * 10 + generation
Init == s = [phase |-> "adopt", binding |-> InitialBinding,
    frameBinding |-> ForeignBinding, raw |-> 1,
    frameRaw |-> IF Foreign = "raw" THEN 2 ELSE 1,
    generation |-> 1, frameGeneration |-> 1,
    identity |-> Identity(ForeignBinding.source, IF Foreign = "raw" THEN 2 ELSE 1, 1),
    cache |-> FALSE, guard |-> TRUE, admission |-> TRUE, closed |-> FALSE,
    boundary |-> FALSE, resumed |-> FALSE, reclaimed |-> FALSE,
    refreshed |-> FALSE, attempted |-> FALSE, reads |-> 0,
    mapped |-> FALSE, parentPin |-> TRUE, insertDuringMapped |-> FALSE,
    sampledAdmission |-> FALSE, resultSound |-> TRUE, resultBound |-> TRUE,
    lifetime |-> TRUE, admitted |-> TRUE, childMatches |-> TRUE, rejected |-> FALSE,
    warm |-> FALSE, warmChild |-> FALSE, warmAfterReclaim |-> FALSE,
    payloadPermission |-> FALSE, selectedSnapshot |-> FALSE]
Adopt == /\ s.phase = "adopt" /\ s.guard /\ s.admission
    /\ LET ok == (s.frameBinding = s.binding /\ s.frameRaw = s.raw)
                 \/ Fault = "SkipAdoption"
       IN s' = [s EXCEPT !.cache = ok, !.phase = "idle",
           !.attempted = TRUE, !.rejected = @ \/ ~ok]
(* Host/poll/terminal/abort/source transitions clear all receiver frames.
   Workspace changes may conservatively clear identity frames too; identity
   itself needs no snapshot, selected payload, or object-read permission. *)
Invalidate == /\ ~s.boundary /\ s.phase = "idle"
    /\ s' = [s EXCEPT !.boundary = TRUE, !.guard = FALSE,
        !.cache = IF Fault = "KeepFrame" THEN @ ELSE FALSE]
Reclaim == /\ s.boundary /\ ~s.guard /\ ~s.reclaimed
    /\ s' = [s EXCEPT !.generation = 2, !.reclaimed = TRUE]
Resume == /\ s.boundary /\ ~s.guard /\ ~s.resumed
    /\ s' = [s EXCEPT !.guard = TRUE, !.resumed = TRUE,
        !.binding = [guard |-> 2, nonce |-> 2,
            source |-> IF Boundary = "source" THEN 2 ELSE s.binding.source]]
ResolveFresh == /\ s.phase = "idle" /\ ~s.cache /\ s.resumed /\ ~s.refreshed
    /\ s.guard /\ s.admission
    /\ s' = [s EXCEPT !.phase = "adopt", !.frameBinding = s.binding,
        !.frameRaw = s.raw, !.frameGeneration = s.generation,
        !.identity = Identity(s.binding.source, s.raw, s.generation), !.refreshed = TRUE]
Close == /\ ~s.closed
    /\ s' = [s EXCEPT !.admission = FALSE, !.closed = TRUE]
Begin == /\ s.phase = "idle" /\ s.cache /\ s.guard /\ s.reads < 2
    /\ LET ok == s.admission \/ Fault = "SkipAdmission"
       IN s' = [s EXCEPT !.phase = IF ok THEN
               IF Operation = "child" THEN "bytes" ELSE "lookup" ELSE "done",
           !.mapped = ok /\ Operation = "child", !.sampledAdmission = s.admission,
           !.rejected = @ \/ ~ok]
DecodeParent == /\ s.phase = "bytes"
    /\ s' = [s EXCEPT !.phase = "postCC", !.mapped = FALSE]
PostParent == /\ s.phase = "postCC"
    /\ s' = [s EXCEPT !.phase = "lookup"]
(* The lookup uses only immutable frame.identity. The cold constructor already
   checked raw/binding and header provenance; no per-hit equality or Weak check
   decides whether it is allowed. Audit only records independent obligations. *)
Lookup == /\ s.phase = "lookup"
    /\ LET accepted == Operation = "identity" \/ s.identity = EncodedIdentity
                         \/ Fault = "SkipChildIdentity"
       IN s' = [s EXCEPT !.phase = "idle", !.reads = @ + 1,
        !.warm = @ \/ accepted, !.warmChild = @ \/ (accepted /\ Operation = "child"),
        !.warmAfterReclaim = @ \/ (accepted /\ s.refreshed /\ s.reclaimed),
        !.rejected = @ \/ ~accepted,
        !.resultSound = @ /\ (~accepted \/ s.identity = Identity(s.binding.source, s.raw, s.generation)),
        !.resultBound = @ /\ (~accepted \/ (s.frameBinding = s.binding /\ s.frameRaw = s.raw)),
        !.lifetime = @ /\ (~accepted \/ (s.guard /\ s.frameGeneration = s.generation)),
        !.childMatches = @ /\ (~accepted \/ Operation = "identity" \/ s.identity = EncodedIdentity),
        !.admitted = @ /\ (~accepted \/ s.sampledAdmission)]
(* Evicting the receiver containing the parent's pin during its mapped callback
   would destroy that mapping. Safe code inserts only after the callback ends. *)
BadInsertion == /\ Fault = "InsertDuringMapped" /\ s.mapped
    /\ s' = [s EXCEPT !.parentPin = FALSE, !.insertDuringMapped = TRUE]
Next == Adopt \/ Invalidate \/ Reclaim \/ Resume \/ ResolveFresh \/ Close
    \/ Begin \/ DecodeParent \/ PostParent \/ Lookup \/ BadInsertion
Spec == Init /\ [][Next]_vars
ChildIdentityMatches == s.childMatches
IdentityCorrect == s.resultSound
FrameOwnerBound == s.resultBound
FrameLifetime == s.lifetime
LiveAdmission == s.admitted
ParentBorrowProtected == s.mapped => s.parentPin
NoInventedPayloadAuthority == ~s.payloadPermission /\ ~s.selectedSnapshot
NoWarmWitness == ~s.warm
NoChildWitness == ~s.warmChild
NoReclaimResumeWitness == ~s.warmAfterReclaim
NoRefusalWitness == ~s.rejected
NoTwiceWitness == s.reads < 2
=============================================================================
