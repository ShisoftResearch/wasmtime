-------------------------- MODULE ReferenceGC --------------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Profile, Addressing, IoErrors, Bounded, Interleave, Fault, Goal
VARIABLE s
vars == <<s>>
Nodes == {1,2,3,4}
Roots == IF Profile="Empty" THEN <<0,0>> ELSE IF Profile="BadRoot" THEN <<5>> ELSE <<1,1,0>>
Edges(n) == CASE n=1 -> <<2,2,0>> [] n=2 -> IF Profile="BadEdge" THEN <<5>> ELSE <<1,0>>
                  [] n=3 -> <<0>> [] n=4 -> <<3>> [] OTHER -> <<>>
SeqSet(xs) == {xs[i]: i \in 1..Len(xs)}
Expand(xs) == xs \cup {t \in Nodes: \E n \in xs \cap Nodes: t \in SeqSet(Edges(n))}
Reach(rs) == LET a==SeqSet(rs) \ {0} IN Expand(Expand(Expand(Expand(a)))) \cap Nodes
Expected == Reach(Roots)
Valid == Profile \notin {"BadRoot","BadEdge"}
Active == s.pc \notin {"Config","Rejected","Done","Recover","Failed"}
Init == s=[pc |-> "Config", permit |-> FALSE, captured |-> FALSE, roots |-> Roots,
 rootsAtCapture |-> Roots, source |-> 0, stamp |-> 0, rootCursor |-> 1,
 queue |-> <<>>, seen |-> {}, scanned |-> {}, active |-> 0, edgeCursor |-> 1,
 rootDone |-> FALSE, traceDone |-> FALSE, imported |-> {}, marked |-> FALSE,
 durable |-> {}, durablePhase |-> "Roots", control |-> FALSE,
 freed |-> {}, crashed |-> FALSE, partialCrash |-> FALSE, retraced |-> FALSE,
 sourceError |-> FALSE, badImport |-> FALSE, appCalls |-> 0]
Start == /\ s.pc="Config"
         /\ IF (Bounded \/ Interleave) /\ Fault#"AcceptUnsupported"
               THEN s'=[s EXCEPT !.pc="Rejected"]
               ELSE s'=[s EXCEPT !.pc="Roots", !.permit=TRUE, !.captured=TRUE]
Root == /\ s.pc="Roots"
        /\ IF s.rootCursor>Len(s.rootsAtCapture)
              THEN s'=[s EXCEPT !.pc="Work", !.rootDone=TRUE,
                                  !.retraced=@ \/ (s.crashed /\ s.partialCrash)]
              ELSE LET target==s.rootsAtCapture[s.rootCursor] IN
                \E ok \in (IF IoErrors THEN BOOLEAN ELSE {TRUE}):
                  IF ~ok \/ (target \notin Nodes \cup {0} /\ Fault#"SkipDangling")
                    THEN s'=[s EXCEPT !.pc="Failed", !.permit=FALSE, !.sourceError=TRUE]
                    ELSE s'=[s EXCEPT !.rootCursor=@+1,
                        !.queue=IF target \in Nodes THEN Append(@,target) ELSE @]
Pop == /\ s.pc="Work" /\ Len(s.queue)>0
       /\ LET node==Head(s.queue) IN
          IF node \in s.seen THEN s'=[s EXCEPT !.queue=Tail(@)]
          ELSE s'=[s EXCEPT !.queue=Tail(@), !.seen=@ \cup {node},
                    !.active=node, !.edgeCursor=1, !.pc="Edges"]
Edge == /\ s.pc="Edges"
        /\ IF s.edgeCursor>Len(Edges(s.active))
              THEN s'=[s EXCEPT !.scanned=@ \cup {s.active}, !.pc="Work"]
              ELSE LET target==Edges(s.active)[s.edgeCursor] IN
                \E ok \in (IF IoErrors THEN BOOLEAN ELSE {TRUE}):
                  IF ~ok \/ (target \notin Nodes \cup {0} /\ Fault#"SkipDangling")
                    THEN s'=[s EXCEPT !.pc="Failed", !.permit=FALSE, !.sourceError=TRUE]
                    ELSE s'=[s EXCEPT !.edgeCursor=@+1,
                         !.queue=IF target \in Nodes THEN Append(@,target) ELSE @]
TraceDone == /\ s.pc="Work"
             /\ (Len(s.queue)=0 \/ Fault="EarlyTraceDone")
             /\ s'=[s EXCEPT !.pc="Import", !.traceDone=TRUE, !.imported=s.durable]
Import == /\ s.pc="Import" /\ s.seen \ s.imported # {}
          /\ \E node \in s.seen \ s.imported:
               s'=[s EXCEPT !.imported=@ \cup {node},
                    !.badImport=@ \/ ~s.traceDone \/ ~s.rootDone \/ s.scanned#s.seen]
PartialFlush == /\ s.pc="Import" /\ s.imported#s.durable
                /\ s'=[s EXCEPT !.durable=s.imported, !.durablePhase="Roots"]
FinishImport == /\ s.pc="Import"
                /\ (s.imported=s.seen \/ Fault="FinishPartial")
                /\ s'=[s EXCEPT !.marked=TRUE, !.pc="Publish"]
Publish == /\ s.pc="Publish"
           /\ s'=[s EXCEPT !.durable=s.imported, !.durablePhase="Complete", !.pc="Authority"]
Authority == /\ s.pc="Authority"
             /\ s'=[s EXCEPT !.control=TRUE, !.pc="Sweep"]
Sweep == /\ s.pc="Sweep"
         /\ IF Nodes \ (s.durable \cup s.freed) # {}
               THEN \E node \in Nodes \ (s.durable \cup s.freed):
                      s'=[s EXCEPT !.freed=@ \cup {node}]
               ELSE s'=[s EXCEPT !.pc="Done", !.permit=(Fault="HoldAfterDone")]
Crash == /\ s.captured /\ ~s.crashed /\ s.pc \notin {"Done","Rejected","Recover"}
         /\ s'=[s EXCEPT !.pc="Recover", !.permit=FALSE, !.crashed=TRUE,
            !.partialCrash=s.durablePhase="Roots" /\ s.durable#{} /\ s.durable#Expected,
            !.queue = <<>>, !.seen={}, !.scanned={}, !.active=0, !.edgeCursor=1,
            !.rootCursor=1, !.rootDone=FALSE, !.traceDone=FALSE,
            !.imported={}, !.marked=FALSE, !.sourceError=FALSE]
Recover == /\ s.pc="Recover"
           /\ IF s.durablePhase="Complete"
                THEN s'=[s EXCEPT !.permit=TRUE, !.pc=IF s.control THEN "Sweep" ELSE "Authority"]
                ELSE IF Fault="ReusePartial" /\ s.durable#{}
                   THEN s'=[s EXCEPT !.permit=TRUE, !.pc="Import", !.seen=s.durable,
                     !.scanned=s.durable, !.imported=s.durable,
                     !.rootDone=TRUE, !.traceDone=TRUE]
                   ELSE s'=[s EXCEPT !.permit=TRUE, !.pc="Roots"]
Application == /\ Fault="AdmitApplication" /\ s.pc="Import" /\ s.appCalls=0
               /\ s'=[s EXCEPT !.roots=Append(@,3), !.appCalls=@+1]
EarlyFree == /\ Fault="FreeBeforeComplete" /\ s.pc="Import" /\ s.freed={}
             /\ s'=[s EXCEPT !.freed={1}]
Spec == Init /\ [][Start \/ Root \/ Pop \/ Edge \/ TraceDone \/ Import \/ PartialFlush \/
    FinishImport \/ Publish \/ Authority \/ Sweep \/ Crash \/ Recover \/ Application \/ EarlyFree]_vars
LiveSafe == s.freed \cap Reach(s.roots)={}
CompletedClosure == s.durablePhase#"Complete" \/ (Valid /\ Expected \subseteq s.durable)
ImportAfterFullTrace == ~s.badImport
ReclaimAuthority == s.freed={} \/ (s.durablePhase="Complete" /\ s.control)
FixedSources == s.roots=s.rootsAtCapture /\ s.source=s.stamp /\ s.appCalls=0
PermitWork == ~Active \/ s.permit
NoArtificialHold == s.pc#"Done" \/ ~s.permit
RejectUnsupported == ~(Bounded \/ Interleave) \/ ~s.captured
Witness == CASE Goal="CycleDone" -> s.pc="Done" /\ {1,2} \subseteq s.durable
 [] Goal="PartialRetrace" -> s.pc="Done" /\ s.partialCrash /\ s.retraced
 [] Goal="SourceAbort" -> s.pc="Failed" /\ s.sourceError /\ s.freed={}
 [] Goal="DeadFreed" -> s.pc="Done" /\ {3,4} \subseteq s.freed
 [] Goal="Release" -> s.pc="Done" /\ ~s.permit
 [] Goal="NullOnly" -> s.pc="Done" /\ s.durable={} /\ s.freed=Nodes
 [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
