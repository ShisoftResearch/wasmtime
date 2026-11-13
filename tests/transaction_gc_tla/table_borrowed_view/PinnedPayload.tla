----------------------------- MODULE PinnedPayload -----------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANTS Fault, Kind, End, CertifiedEnd, InitiallyCommitted
VARIABLE s
vars == <<s>>
Init == s = [guard |-> TRUE, generation |-> 1, certifiedGeneration |-> 0,
    writerMap |-> 1, cachedMap |-> 1, cachedPrefix |-> 16,
    pinMap |-> 1, pinPrefix |-> 16, pinAlive |-> TRUE,
    mappedPrefix |-> 16, publishedPrefix |-> 16,
    committed |-> InitiallyCommitted, authenticated |-> FALSE,
    remapped |-> FALSE, cacheReplaced |-> FALSE, controlChanged |-> FALSE,
    payload |-> 17, callback |-> FALSE, escaped |-> FALSE,
    reads |-> <<>>, rejected |-> FALSE, reused |-> FALSE]
GrowWriter == /\ ~s.remapped
    /\ s' = [s EXCEPT !.writerMap = 2, !.mappedPrefix = 32, !.remapped = TRUE]
PublishGrowth == /\ s.mappedPrefix = 32 /\ s.publishedPrefix = 16
    /\ s' = [s EXCEPT !.publishedPrefix = 32]
ReplaceCache == /\ s.mappedPrefix = 32 /\ ~s.cacheReplaced
    /\ s' = [s EXCEPT !.cachedMap = 2, !.cachedPrefix = 32,
        !.cacheReplaced = TRUE,
        !.pinAlive = IF Fault = "UnmapPinned" THEN FALSE ELSE @]
ColdRepin == /\ ~s.callback /\ s.pinPrefix < s.cachedPrefix
    /\ s' = [s EXCEPT !.pinMap = s.cachedMap, !.pinPrefix = s.cachedPrefix,
        !.pinAlive = TRUE]
Commit == /\ ~s.committed
    /\ s' = [s EXCEPT !.committed = TRUE]
Authenticate == /\ ~s.authenticated /\ s.guard
    /\ ((Kind = "payload" /\ s.committed) \/ Fault = "ExposeMutable")
    /\ 4 < End /\ End <= CertifiedEnd
    /\ End <= s.pinPrefix /\ End <= s.publishedPrefix
    /\ s' = [s EXCEPT !.authenticated = TRUE, !.certifiedGeneration = s.generation]
Reject == /\ ~s.authenticated /\ ~s.rejected
    /\ (~(Kind = "payload" /\ s.committed) \/ End > CertifiedEnd
        \/ End > s.pinPrefix \/ End > s.publishedPrefix)
    /\ s' = [s EXCEPT !.rejected = TRUE]
BeginCallback == /\ s.authenticated /\ ~s.callback /\ Len(s.reads) = 0
    /\ (s.guard \/ Fault = "PinWithoutUser")
    /\ s' = [s EXCEPT !.callback = TRUE]
Decode == /\ s.callback /\ Len(s.reads) = 0
    /\ s' = [s EXCEPT !.reads = Append(@,[
        lifetime |-> s.guard /\ s.certifiedGeneration = s.generation,
        mapped |-> s.pinAlive /\ (Fault # "UseWriterMap" \/ ~s.remapped),
        immutable |-> Kind = "payload" /\ s.committed /\ s.payload = 17,
        bounds |-> End <= CertifiedEnd /\ End <= s.pinPrefix /\ End <= s.publishedPrefix,
        aligned |-> Fault # "AlignedU64Reference",
        remapped |-> s.remapped, replaced |-> s.cacheReplaced]),
        !.escaped = Fault = "EscapePointer", !.callback = FALSE]
ReleaseUser == /\ ~s.callback /\ s.guard
    /\ s' = [s EXCEPT !.guard = FALSE]
ReuseBacking == /\ ~s.guard /\ ~s.reused
    /\ s' = [s EXCEPT !.generation = 2, !.reused = TRUE]
UpdateControl == /\ ~s.controlChanged
    /\ s' = [s EXCEPT !.controlChanged = TRUE]
IllegalPayloadWrite == /\ Fault = "WritePayload" /\ s.authenticated
    /\ s.payload = 17
    /\ s' = [s EXCEPT !.payload = 18]
Next == GrowWriter \/ PublishGrowth \/ ReplaceCache \/ ColdRepin \/ Commit
    \/ Authenticate \/ Reject \/ BeginCallback \/ Decode \/ ReleaseUser
    \/ ReuseBacking \/ UpdateControl \/ IllegalPayloadWrite
Spec == Init /\ [][Next]_vars
ReadLifetime == \A i \in 1..Len(s.reads) : s.reads[i].lifetime
ReadMapping == \A i \in 1..Len(s.reads) : s.reads[i].mapped
ReadImmutable == \A i \in 1..Len(s.reads) : s.reads[i].immutable
ReadBounds == \A i \in 1..Len(s.reads) : s.reads[i].bounds
BytewiseAlignment == \A i \in 1..Len(s.reads) : s.reads[i].aligned
NoPointerEscape == ~s.escaped
NoReadWitness == Len(s.reads) = 0
NoRemapReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].remapped
NoCacheReplaceReadWitness == ~\E i \in 1..Len(s.reads) : s.reads[i].replaced
NoRejectWitness == ~s.rejected
=============================================================================
