------------------- MODULE DirectAdapter -------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES count, operation, guard, owner, batchOwner, stream, batchStream,
          phase, forwarded, target, passedGuard, effects, result
vars == <<count,operation,guard,owner,batchOwner,stream,batchStream,phase,
          forwarded,target,passedGuard,effects,result>>
NativeOK == (operation # "PrepareGC" \/ guard) /\
            (operation # "Write" \/ (owner=batchOwner /\ stream=batchStream))
Init == /\ count \in 0..2 /\ operation \in {"PrepareGC","Prepare","Write"}
        /\ guard \in BOOLEAN /\ owner \in 1..2 /\ batchOwner \in 1..2
        /\ stream \in 1..2 /\ batchStream \in 1..2
        /\ phase="Entry" /\ forwarded=FALSE /\ target=0 /\ passedGuard=FALSE
        /\ effects=0 /\ result="None"
Enter == /\ phase="Entry"
         /\ IF count # 1 /\ Fault # "AllowMulti"
              THEN /\ result'="Unsupported" /\ phase'="Done" /\ forwarded'=FALSE
              ELSE /\ result'="None" /\ phase'="Native" /\ forwarded'=TRUE
         /\ target'=IF Fault="WrongRegion" THEN 1 ELSE 0
         /\ passedGuard'=IF Fault="DropGuard" THEN FALSE ELSE guard
         /\ effects'=IF Fault="EarlyEffect" THEN 1 ELSE 0
         /\ UNCHANGED <<count,operation,guard,owner,batchOwner,stream,batchStream>>
Native == /\ phase="Native"
          /\ LET ok == IF Fault="BypassNative" THEN TRUE ELSE
                  ((operation # "PrepareGC" \/ passedGuard) /\
                   (operation # "Write" \/ (owner=batchOwner /\ stream=batchStream)))
             IN /\ result'=IF ok THEN "Accepted" ELSE "NativeRefusal"
                /\ effects'=IF ok THEN 1 ELSE 0
          /\ phase'="Done"
          /\ UNCHANGED <<count,operation,guard,owner,batchOwner,stream,batchStream,forwarded,target,passedGuard>>
Stop == /\ phase="Done" /\ UNCHANGED vars
Spec == Init /\ [][Enter \/ Native \/ Stop]_vars
OnlySingle == count # 1 => (~forwarded /\ effects=0)
ExactForward == forwarded => (target=0 /\ passedGuard=guard)
NativePreserved == phase="Done" /\ count=1 =>
    (result=(IF NativeOK THEN "Accepted" ELSE "NativeRefusal") /\ effects=(IF NativeOK THEN 1 ELSE 0))
NoGCWitness == ~(phase="Done" /\ operation="PrepareGC" /\ result="Accepted")
NoWriteWitness == ~(phase="Done" /\ operation="Write" /\ result="Accepted")
NoGuardRefusalWitness == ~(phase="Done" /\ count=1 /\ operation="PrepareGC" /\ ~guard /\ result="NativeRefusal")
NoMultiWitness == ~(phase="Done" /\ count=2 /\ result="Unsupported" /\ effects=0)
============================================================
