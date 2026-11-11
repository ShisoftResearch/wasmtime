--------------------------- MODULE ReconcileBatch ---------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANTS Fault, Budget, Limit, MaxFailures
Costs == <<1,1,5,1>>
N == Len(Costs)
VARIABLES cursor, installed, used, count, phase, failures, authority,
          largeSeen, batchSeen, errorSeen, recovered
vars == <<cursor, installed, used, count, phase, failures, authority,
          largeSeen, batchSeen, errorSeen, recovered>>
Init == /\ cursor = 1 /\ installed = <<>> /\ used = 0 /\ count = 0
        /\ phase = "Open" /\ failures = 0 /\ authority = "E"
        /\ largeSeen = FALSE /\ batchSeen = FALSE
        /\ errorSeen = FALSE /\ recovered = FALSE
CanFit == IF cursor > N THEN FALSE ELSE
            count < Limit /\ (used + Costs[cursor] <= Budget \/ count = 0)
Install ==
    /\ phase = "Open" /\ CanFit
    /\ installed' = Append(installed, cursor)
    /\ cursor' = cursor+1 /\ used' = used+Costs[cursor] /\ count' = count+1
    /\ largeSeen' = (largeSeen \/ Costs[cursor] > Budget)
    /\ batchSeen' = (batchSeen \/ count' > 1)
    /\ recovered' = (recovered \/ errorSeen)
    /\ UNCHANGED <<phase, failures, authority, errorSeen>>
Fail ==
    /\ phase = "Open" /\ cursor <= N /\ failures < MaxFailures
    /\ failures' = failures+1 /\ phase' = "Error" /\ errorSeen' = TRUE
    /\ cursor' = IF Fault = "SkipFailed" THEN cursor+1 ELSE cursor
    /\ authority' = IF Fault = "PublishFailed" THEN "F" ELSE authority
    /\ UNCHANGED <<installed, used, count, largeSeen, batchSeen, recovered>>
NextSlice ==
    /\ phase = "Open" /\ cursor <= N /\ ~CanFit
    /\ used' = 0 /\ count' = 0
    /\ UNCHANGED <<cursor, installed, phase, failures, authority,
                   largeSeen, batchSeen, errorSeen, recovered>>
(* Not a blind runtime retry: after revalidation/reconstruction, model the
   same already installed prefix. An uncertain native error must retain fences. *)
Recover ==
    /\ phase = "Error" /\ phase' = "Open" /\ used' = 0 /\ count' = 0
    /\ UNCHANGED <<cursor, installed, failures, authority,
                   largeSeen, batchSeen, errorSeen, recovered>>
Finish ==
    /\ phase = "Open" /\ cursor = N+1 /\ phase' = "Done"
    /\ UNCHANGED <<cursor, installed, used, count, failures, authority,
                   largeSeen, batchSeen, errorSeen, recovered>>
Next == Install \/ Fail \/ NextSlice \/ Recover \/ Finish
Spec == Init /\ [][Next]_vars
Prefix == installed = SubSeq(<<1,2,3,4>>,1,cursor-1)
Bounded == count <= Limit /\ (used <= Budget \/ count = 1)
NoAuthority == authority = "E"
Finished == phase = "Done" => installed = <<1,2,3,4>>
NoBatchWitness == ~batchSeen
NoLargeWitness == ~largeSeen
NoRecoveryWitness == ~(phase = "Done" /\ recovered)
=============================================================================
