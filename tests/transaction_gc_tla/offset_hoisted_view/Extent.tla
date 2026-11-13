----------------------------- MODULE Extent -----------------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, Layout, Shape, Mode
VARIABLE s
vars == <<s>>
(* Abstract bytes: six blocks, four cached proofs, a two-byte value stride.
   Scaling preserves crossing, prefix, relative-range and eviction obligations;
   it is not the native ABI. Payload excludes all mutable control/header bytes. *)
Start == 3
End == 23
Blocks == 0..5
PayloadBytes == End - Start
Prefix == IF Shape = "array" THEN 2 ELSE 0
Elements == (PayloadBytes - Prefix) \div 2
HeaderCount == IF Layout = "shape" THEN Elements - 1 ELSE Elements
AllocationEnd == IF Layout = "allocation" THEN 21 ELSE 23
Tail == IF Layout = "tail" THEN 21 ELSE 23
PinEnd == IF Layout = "pin" THEN 21 ELSE 23
PinStart == IF Layout = "offset" THEN 4 ELSE Start
PinSource == IF Layout = "source" THEN 2 ELSE 1
Committed == Layout # "pending"
Immutable == Layout # "control"
ShapeOK == HeaderCount = Elements /\ Layout # "divisibility"
BlockAvailable(b) == Layout # "unproven" \/ b # 5
BlockOK(b) == Layout # "malformedBlock" \/ b # 5
Init == s = [phase |-> "pin", scan |-> 0, scanned |-> {}, cache |-> {0,1,2,3},
    certified |-> FALSE, shapeCertified |-> FALSE, adopted |-> FALSE,
    pinAlive |-> TRUE, remapped |-> FALSE, evicted |-> FALSE,
    body |-> 17, count |-> 0, exposed |-> FALSE, returnedLen |-> FALSE,
    afterEviction |-> FALSE, afterRemap |-> FALSE, rejected |-> FALSE,
    badValueRejected |-> FALSE, bounds |-> TRUE, blocks |-> TRUE,
    stable |-> TRUE, shapeSound |-> TRUE, escaped |-> FALSE]
PinOK == PinEnd = End /\ PinStart = Start /\ PinSource = 1 /\ Layout # "unsupported"
Pin == /\ s.phase = "pin"
    /\ s' = [s EXCEPT !.phase = IF PinOK \/ Fault = "SkipPin" THEN "scan" ELSE "cold",
        !.rejected = ~(PinOK \/ Fault = "SkipPin")]
Scan == /\ s.phase = "scan" /\ s.scan \in Blocks
    /\ LET valid == BlockAvailable(s.scan) /\ BlockOK(s.scan)
       IN s' = [s EXCEPT !.phase = IF valid THEN "scan" ELSE "cold",
           !.rejected = ~valid, !.scanned = IF valid THEN @ \cup {s.scan} ELSE @,
           !.cache = IF valid THEN {b \in 0..s.scan : b + 4 > s.scan} ELSE @,
           !.scan = @ + 1]
SkipScan == /\ s.phase = "scan" /\ s.scan = 5 /\ Fault = "SkipFullScan"
    /\ s' = [s EXCEPT !.scan = 6]
Certify == /\ s.phase = "scan" /\ s.scan = 6
    /\ LET extent == End <= AllocationEnd /\ End <= Tail
           immutable == Committed /\ Immutable
           shape == ShapeOK
           ok == (extent \/ Fault = "SkipExtent")
              /\ (immutable \/ Fault = "SkipImmutable")
              /\ (shape \/ Fault = "SkipShape")
       IN s' = [s EXCEPT !.phase = IF ok THEN "adopt" ELSE "cold",
           !.certified = ok, !.shapeCertified = ok, !.rejected = ~ok]
Adopt == /\ s.phase = "adopt"
    /\ s' = [s EXCEPT !.phase = "warm", !.adopted = TRUE]
Evict == /\ s.adopted /\ ~s.evicted
    /\ s' = [s EXCEPT !.cache = {}, !.evicted = TRUE]
Remap == /\ s.adopted /\ ~s.remapped
    /\ s' = [s EXCEPT !.remapped = TRUE,
        !.pinAlive = IF Fault = "UnmapPin" THEN FALSE ELSE @]
Mutate == /\ Fault = "MutatePayload" /\ s.adopted /\ s.body = 17
    /\ s' = [s EXCEPT !.body = 18]
(* No allocation, source identity or blockproof check in the hoisted read.
   The cache-based comparator refuses a missing touched proof. *)
Read(kind, i) == /\ s.phase = "warm" /\ s.count < 2
    /\ LET isLen == kind = "len"
           requested == (kind = Shape /\ i < HeaderCount)
                     \/ (isLen /\ Shape = "array")
           offset == IF isLen THEN 0 ELSE Prefix + i * 2
           last == Start + offset + 2
           touched == (Start + offset) \div 4 .. (last - 1) \div 4
           project == requested \/ Fault = "SkipRequest"
           inPin == offset + 2 <= PinEnd - PinStart
           cacheOK == Mode = "hoisted" \/ touched \subseteq s.cache
           access == project /\ (isLen \/ (inPin /\ cacheOK))
           bytes == access /\ ~isLen
       IN s' = [s EXCEPT !.count = @ + 1,
           !.exposed = @ \/ bytes, !.returnedLen = @ \/ (access /\ isLen),
           !.afterEviction = @ \/ (bytes /\ s.evicted),
           !.afterRemap = @ \/ (bytes /\ s.remapped),
           !.rejected = @ \/ ~access,
           !.badValueRejected = @ \/ (bytes /\ Layout = "badValue" /\ Fault # "SkipDecoder"),
           !.bounds = @ /\ (~bytes \/ (last <= AllocationEnd /\ last <= Tail /\ last <= PinEnd)),
           !.blocks = @ /\ (~bytes \/ (touched \subseteq s.scanned /\ \A b \in touched : BlockOK(b))),
           !.stable = @ /\ (~bytes \/ (s.pinAlive /\ PinSource = 1 /\ PinStart = Start /\ Committed /\ Immutable /\ s.body = 17)),
           !.shapeSound = @ /\ (~access \/ (requested /\ ShapeOK /\
               (Layout # "badValue" \/ isLen \/ Fault # "SkipDecoder"))),
           !.escaped = @ \/ (bytes /\ Fault = "EscapePointer")]
Next == Pin \/ Scan \/ SkipScan \/ Certify \/ Adopt \/ Evict \/ Remap \/ Mutate
    \/ (\E kind \in {"struct", "array", "len", "bulk"}, i \in 0..10 : Read(kind,i))
Spec == Init /\ [][Next]_vars
ColdPinAuthenticated == s.certified => PinOK
WholeExtentCertified == s.certified => s.scanned = Blocks
ColdShapeCertified == s.shapeCertified => ShapeOK
ReadBounds == s.bounds
ReadBlocks == s.blocks
ReadImmutableMapping == s.stable
RequestAndDecoderSafe == s.shapeSound
NoMappedEscape == ~s.escaped
NoWarmWitness == ~s.exposed
NoEvictedWarmWitness == ~s.afterEviction
NoRemappedWarmWitness == ~s.afterRemap
NoLengthWitness == ~s.returnedLen
NoFallbackWitness == ~s.rejected
NoBadValueWitness == ~s.badValueRejected
=============================================================================
