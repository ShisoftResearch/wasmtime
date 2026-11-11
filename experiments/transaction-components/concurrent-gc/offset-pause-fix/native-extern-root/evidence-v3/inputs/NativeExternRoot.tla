---- MODULE NativeExternRoot ----
EXTENDS Naturals
CONSTANTS RootClass, Native, Persistent, Kind, Fault, Witness
VARIABLES phase, effects, lp, restored, refused
vars == <<phase,effects,lp,restored,refused>>
Supported == ~Native \/ ~Persistent \/ Kind="object"
Init == /\ RootClass \in {"pglobal","ttable"} /\ phase="preflight" /\ effects=0 /\ lp=0 /\ restored="original" /\ refused=FALSE
Guard == /\ phase="preflight"
 /\ phase'=(IF Supported \/ Fault\in {"silentnull","lateguard"} \/ (Fault="trustsome" /\ Kind="wrappedScalar") THEN "install" ELSE "refused")
 /\ refused'=(~Supported /\ Fault#"silentnull" /\ Fault#"lateguard" /\ Fault#"trustsome")
 /\ UNCHANGED <<effects,lp,restored>>
Install == /\ phase="install" /\ effects'=1
 /\ phase'=(IF ~Supported /\ Fault="lateguard" THEN "refused" ELSE "publish")
 /\ refused'=(~Supported /\ Fault="lateguard")
 /\ UNCHANGED <<lp,restored>>
Publish == /\ phase="publish" /\ lp'=(IF Native /\ Persistent THEN 1 ELSE 0)
 /\ phase'="recover" /\ UNCHANGED <<effects,restored,refused>>
Recover == /\ phase="recover" /\ restored'=(IF ~Supported THEN "null" ELSE "value") /\ phase'="done"
 /\ UNCHANGED <<effects,lp,refused>>
Next == Guard \/ Install \/ Publish \/ Recover
Spec == Init /\ [][Next]_vars
NoUnsupportedAcceptance == ~Supported => lp=0
RefusalBeforeEffects == refused => effects=0 /\ lp=0 /\ restored="original"
NoSilentNull == phase="done" => restored="value"
NotWitness == ~((Witness="refusal" /\ refused) \/ (Witness="positive" /\ phase="done"))
====
