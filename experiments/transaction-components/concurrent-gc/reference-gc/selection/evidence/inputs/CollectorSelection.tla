----------------------- MODULE CollectorSelection -----------------------
EXTENDS Naturals
CONSTANTS Fault, Scenario, Scope, Goal
VARIABLE s
vars == <<s>>
Kinds == {"Retained","Parallel","Reference"}
Code(k) == CASE k="Retained" -> 0 [] k="Parallel" -> 1 [] OTHER -> 2
OldCode(k) == IF k="Parallel" THEN 1 ELSE 0
Stages == IF Scope="Complete" THEN {"Complete"} ELSE
          IF Scope="Incomplete" THEN {"Roots","Marking"} ELSE {"Roots","Marking","Complete"}
Init == \E k \in Kinds, phase \in Stages, interleave \in BOOLEAN,
            cursor \in {0,1}, pending \in {0,1}:
        s=[pc |-> "Stored", origin |-> k, selected |-> k, sidecar |-> k,
           marker |-> IF Scenario="Invalid" THEN 3 ELSE IF Fault="BoolCollapse" THEN OldCode(k) ELSE Code(k),
           phase |-> phase, interleave |-> interleave, cursor |-> cursor,
           pending |-> pending, tampered |-> FALSE, rewritten |-> FALSE,
           accepted |-> FALSE]
Tamper == /\ s.pc="Stored" /\ ~s.tampered
          /\ \E target \in Kinds \ {s.origin}:
              s'=[s EXCEPT !.selected=target, !.sidecar=target, !.tampered=TRUE]
Rewrite == /\ s.pc="Stored" /\ ~s.rewritten
           /\ s'=[s EXCEPT !.rewritten=TRUE,
                    !.marker=IF Fault="DropKindAtClose" THEN 0 ELSE @]
GenericValid == s.phase#"Complete" \/ s.pending=0
ImportShape == s.phase="Complete" \/ s.selected="Retained" \/
               (s.phase="Roots" /\ s.cursor=0 /\ s.pending=0)
ExclusiveRef == s.selected#"Reference" \/ ~s.interleave
ValidSelection == s.sidecar=s.selected /\ s.marker=Code(s.selected)
Open == /\ s.pc="Stored"
        /\ LET known==IF Fault="OldCeiling" THEN s.marker<=1 ELSE s.marker<=2
               markerMatch==CASE Fault="IgnoreMarker" -> TRUE
                  [] Fault="BoolCollapse" -> s.marker=OldCode(s.selected)
                  [] Fault="LegacyRef0" -> s.marker=Code(s.selected) \/ (s.selected="Reference" /\ s.marker=0)
                  [] OTHER -> s.marker=Code(s.selected)
               shape==IF Fault="SkipReferenceShape" /\ s.selected="Reference" THEN TRUE ELSE ImportShape
               exclusive==IF Fault="SkipCompleteExclusive" /\ s.phase="Complete" THEN TRUE ELSE ExclusiveRef
           IN s'=[s EXCEPT !.pc="Opened",
                 !.accepted=known /\ GenericValid /\ s.sidecar=s.selected /\ markerMatch /\ shape /\ exclusive]
Spec == Init /\ [][Tamper \/ Rewrite \/ Open]_vars
ExactOrigin == ~s.accepted \/ s.selected=s.origin
ExactMarker == ~s.accepted \/ s.marker=Code(s.selected)
NoUnknown == ~s.accepted \/ s.marker \in {0,1,2}
ReferenceExclusive == ~s.accepted \/ ExclusiveRef
ImportedShape == ~s.accepted \/ ImportShape
RewritePreservesKind == ~(s.rewritten /\ Scenario#"Invalid") \/
                        s.marker=(IF Fault="BoolCollapse" THEN OldCode(s.origin) ELSE Code(s.origin))
AcceptValid == ~(s.pc="Opened" /\ Scenario#"Invalid" /\ ~s.tampered /\
                  GenericValid /\ ImportShape /\ ExclusiveRef /\ ValidSelection) \/ s.accepted
Witness == CASE Goal="ReferenceComplete" -> s.accepted /\ s.origin="Reference" /\ s.phase="Complete"
 [] Goal="ReferencePartial" -> s.accepted /\ s.origin="Reference" /\ s.phase="Roots"
 [] Goal="ParallelPartial" -> s.accepted /\ s.origin="Parallel" /\ s.phase="Roots"
 [] Goal="RetainedCursor" -> s.accepted /\ s.origin="Retained" /\ s.phase="Marking" /\ s.cursor=1 /\ s.pending=1
 [] Goal="TamperRejected" -> s.pc="Opened" /\ s.tampered /\ ~s.accepted
 [] Goal="RewriteReference" -> s.accepted /\ s.origin="Reference" /\ s.rewritten /\ s.marker=2
 [] OTHER -> FALSE
NotWitness == ~Witness
=======================================================================
