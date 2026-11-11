--------------------- MODULE ReportEpoch ---------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, cycle, floor, move, report, complete, crashes, moves
vars == <<phase,cycle,floor,move,report,complete,crashes,moves>>
Init == /\ phase="Tracing" /\ cycle=2 /\ floor=3 /\ move=0
        /\ report=2 /\ complete=FALSE /\ crashes=0 /\ moves=0
Slice == /\ phase="Tracing" /\ report'=cycle
         /\ UNCHANGED <<phase,cycle,floor,move,complete,crashes,moves>>
TraceDone == /\ phase="Tracing" /\ phase'="Compacting" /\ report'=cycle
             /\ complete'=TRUE /\ UNCHANGED <<cycle,floor,move,crashes,moves>>
Relocate == /\ phase \in {"Tracing","Compacting"} /\ moves<2
            /\ move'=floor /\ floor'=floor+1 /\ moves'=moves+1
            /\ report'=IF Fault="ReplaceCycle" /\ phase="Compacting" THEN floor ELSE cycle
            /\ complete'=(phase="Compacting")
            /\ phase'=IF phase="Compacting" THEN "Done" ELSE "Tracing"
            /\ UNCHANGED <<cycle,crashes>>
NoMove == /\ phase="Compacting" /\ phase'="Done" /\ report'=cycle /\ complete'=TRUE
          /\ UNCHANGED <<cycle,floor,move,crashes,moves>>
Crash == /\ phase="Tracing" /\ crashes<1 /\ phase'="Recover" /\ report'=0
         /\ crashes'=crashes+1 /\ complete'=FALSE /\ UNCHANGED <<cycle,floor,move,moves>>
Recover == /\ phase="Recover" /\ phase'="Tracing"
           /\ report'=IF Fault="RecoverMove" /\ move>0 THEN move ELSE cycle
           /\ UNCHANGED <<cycle,floor,move,complete,crashes,moves>>
NextCycle == /\ phase="Done" /\ cycle=2 /\ phase'="Tracing"
             /\ cycle'=IF Fault="ReuseCycle" THEN 1 ELSE floor
             /\ report'=cycle' /\ floor'=floor+1 /\ complete'=FALSE /\ moves'=0
             /\ UNCHANGED <<move,crashes>>
Stop == /\ phase="Done" /\ UNCHANGED vars
Spec == Init /\ [][Slice \/ TraceDone \/ Relocate \/ NoMove \/ Crash \/ Recover \/ NextCycle \/ Stop]_vars
CycleIdentity == phase # "Recover" => report=cycle
SeparateAuthority == floor>cycle /\ floor>move /\ (move=0 \/ move # cycle)
NoReuse == cycle>=2
CompleteCorrect == complete => phase \in {"Compacting","Done"}
NoAutomaticWitness == ~(phase="Done" /\ cycle=2 /\ move>cycle /\ report=cycle)
NoTracingMoveWitness == ~(phase="Tracing" /\ cycle=2 /\ move>cycle /\ ~complete)
NoRecoveryWitness == ~(phase="Tracing" /\ crashes=1 /\ move>cycle /\ report=cycle)
==============================================================
