---------------- MODULE PinnedFileKey ----------------
EXTENDS Integers, FiniteSets
CONSTANTS Fault, Goal
VARIABLE s
vars == <<s>>
(* IDs distinguish open file descriptions/objects; numeric key and fd slot
   can be reused only after the final real file owner drops. The native-key
   token alone is NOT a file owner. No mutation-authority claim is modeled. *)
Init == s=[refs |-> 1, file |-> 1, key |-> 1, savedFile |-> 1,
 savedKey |-> 1, pathFile |-> 1, extent |-> 4, originalExtent |-> 4,
 changedPath |-> FALSE, remapped |-> FALSE, reopened |-> FALSE,
 cloned |-> FALSE, queried |-> FALSE, rejected |-> FALSE, unsafe |-> FALSE]
Clone == /\ s.refs=1 /\ ~s.cloned
 /\ s'=[s EXCEPT !.refs=2, !.cloned=TRUE]
Close == /\ s.refs>0
 /\ s'=[s EXCEPT !.refs=@-1]
ReplacePath == /\ ~s.changedPath
 /\ s'=[s EXCEPT !.pathFile=2, !.changedPath=TRUE]
Remap == /\ s.refs>0 /\ ~s.remapped
 /\ s'=[s EXCEPT !.extent=2, !.remapped=TRUE]
(* Same numeric inode key after all original descriptors close is permitted.
   The new mapping authenticates its actual new File during construction. *)
Reopen == /\ s.refs=0 /\ ~s.reopened
 /\ s'=[s EXCEPT !.refs=1, !.file=2, !.key=1, !.savedFile=2,
 !.savedKey=1, !.extent=4, !.originalExtent=4, !.reopened=TRUE]
ReuseWithoutPin == /\ Fault="BareKey" /\ s.refs=0 /\ ~s.reopened
 /\ s'=[s EXCEPT !.file=2, !.key=1, !.reopened=TRUE]
ReplaceDescriptor == /\ Fault="ReplaceDescriptor" /\ s.refs>0 /\ ~s.reopened
 /\ s'=[s EXCEPT !.file=2, !.key=2, !.reopened=TRUE]
ObservedKey == IF Fault="PathKey" /\ s.changedPath THEN 2 ELSE s.savedKey
Bound == s.refs>0 /\ s.savedFile=s.file
Query == /\ ~s.queried /\ (s.refs>0 \/ Fault="BareKey")
 /\ s'=[s EXCEPT !.queried=TRUE,
 !.unsafe=@ \/ ~Bound \/ ObservedKey#s.key]
Range == /\ s.refs>0 /\ ~s.queried
 /\ LET bound == IF Fault="CacheGeometry" THEN s.originalExtent ELSE s.extent IN
    IF 3<=bound THEN s'=[s EXCEPT !.queried=TRUE,
       !.unsafe=@ \/ 3>s.extent \/ ~Bound]
    ELSE s'=[s EXCEPT !.queried=TRUE, !.rejected=TRUE]
Next == Clone \/ Close \/ ReplacePath \/ Remap \/ Reopen \/ ReuseWithoutPin \/ ReplaceDescriptor \/ Query \/ Range
Spec == Init /\ [][Next]_vars
IdentityAndRange == ~s.unsafe
Witness == CASE Goal="PathIndependent" -> s.changedPath /\ s.queried /\ s.file=1 /\ ~s.unsafe
 [] Goal="AliasPinned" -> s.cloned /\ s.refs=1 /\ s.queried /\ ~s.reopened
 [] Goal="RemapRejected" -> s.remapped /\ s.rejected
 [] Goal="FreshABA" -> s.reopened /\ s.savedFile=2 /\ s.queried /\ ~s.unsafe
 [] OTHER -> FALSE
NotWitness == ~Witness
========================================================
