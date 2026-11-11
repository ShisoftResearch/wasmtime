---- MODULE ExternSemanticABI ----
EXTENDS Naturals
CONSTANTS Any, Channel, SourceBound, TargetBound, Fault, Witness
VARIABLES phase, representation, presentation, resolvedIdentity, resultWidth, accepted, refused
vars == <<phase,representation,presentation,resolvedIdentity,resultWidth,accepted,refused>>
WantedWidth == IF Any THEN 64 ELSE 32
Init == /\ Channel\in {"global","table"} /\ phase="normalize" /\ representation="unset"
 /\ presentation=0 /\ resolvedIdentity=0 /\ resultWidth=0 /\ accepted=FALSE /\ refused=FALSE
Normalize == /\ phase="normalize"
 /\ phase'=(IF SourceBound \/ Fault="weaken" THEN "history" ELSE "refused")
 /\ representation'=(IF Fault="keepraw" THEN "sourceStoreBridge1" ELSE "durableIdentity1")
 /\ presentation'=(IF Fault="mixabi" THEN 96-WantedWidth ELSE WantedWidth)
 /\ refused'=(~SourceBound /\ Fault#"weaken")
 /\ UNCHANGED <<resolvedIdentity,resultWidth,accepted>>
Materialize == /\ phase="history" /\ phase'="done"
 /\ accepted'=(TargetBound \/ Fault="weaken")
 /\ refused'=(~TargetBound /\ Fault#"weaken")
 /\ resolvedIdentity'=(IF TargetBound \/ Fault="weaken" THEN IF representation="sourceStoreBridge1" THEN 2 ELSE 1 ELSE 0)
 /\ resultWidth'=presentation
 /\ UNCHANGED <<representation,presentation>>
Next == Normalize \/ Materialize
Spec == Init /\ [][Next]_vars
NoLocalHistory == phase="history" => representation="durableIdentity1"
IdentityCorrect == accepted => resolvedIdentity=1
PresentationCorrect == accepted => resultWidth=WantedWidth
RegistrationStrict == accepted => SourceBound /\ TargetBound
RefusalNoResolution == refused => resolvedIdentity=0
NotWitness == ~((Witness="portable" /\ accepted /\ phase="done") \/ (Witness="refusal" /\ refused))
====
