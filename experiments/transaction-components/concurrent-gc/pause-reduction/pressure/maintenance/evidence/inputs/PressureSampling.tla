-------------------------- MODULE PressureSampling --------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANT Fault
VARIABLES storage, cursor, scan, initialized, published, pressure, hold,
          reprobe, cycles, failed, admitted, nativeOpen, allocationSafe,
          holdReceipt, publicationFrozen, fresh, churned
vars == <<storage, cursor, scan, initialized, published, pressure, hold,
          reprobe, cycles, failed, admitted, nativeOpen, allocationSafe,
          holdReceipt, publicationFrozen, fresh, churned>>
Blocks == 1..4
Pressure(image) == \E r \in {1, 2}: image[2*r-1] + image[2*r] = 0
\* Two blocks per region: free count + largest run distinguish every geometry.
Geometry(image) == <<image[1]+image[2], image[1]*image[2],
                    image[3]+image[4], image[3]*image[4]>>
Init == /\ storage \in [Blocks -> {0, 1}] /\ cursor = 0 /\ scan = <<>>
        /\ initialized = FALSE /\ published = <<0,0,0,0>>
        /\ pressure = FALSE /\ hold = FALSE /\ reprobe = FALSE
        /\ cycles = 0 /\ failed = FALSE /\ admitted = FALSE
        /\ nativeOpen = TRUE /\ allocationSafe = TRUE /\ holdReceipt = FALSE
        /\ publicationFrozen = FALSE /\ fresh = FALSE /\ churned = FALSE
Start == /\ cursor = 0 /\ cursor' = 1 /\ scan' = <<>>
         /\ fresh' = FALSE /\ admitted' = FALSE /\ churned' = FALSE
         /\ UNCHANGED <<storage, initialized, published, pressure, hold,
                         reprobe, cycles, failed, nativeOpen, allocationSafe,
                         holdReceipt, publicationFrozen>>
Batch == /\ cursor \in 1..3
         /\ scan' = Append(scan, storage[cursor]) /\ cursor' = cursor+1
         /\ hold' = IF Fault = "partial-hold" THEN FALSE ELSE hold
         /\ fresh' = FALSE /\ admitted' = FALSE
         /\ UNCHANGED <<storage, initialized, published, pressure, reprobe,
                         cycles, failed, nativeOpen, allocationSafe,
                         holdReceipt, publicationFrozen, churned>>
Finish == LET image == Append(scan, storage[4])
              held == IF reprobe THEN Pressure(image)
                      ELSE hold /\ Pressure(image)
                           /\ Geometry(published) = Geometry(image)
          IN /\ cursor = 4 /\ published' = image /\ initialized' = TRUE
             /\ pressure' = Pressure(image) /\ hold' = held /\ holdReceipt' = held
             /\ publicationFrozen' = (~initialized \/ reprobe \/ pressure \/ failed)
             /\ reprobe' = FALSE /\ failed' = FALSE /\ fresh' = TRUE
             /\ cursor' = 0 /\ scan' = <<>> /\ admitted' = FALSE
             /\ UNCHANGED <<storage, cycles, nativeOpen, allocationSafe, churned>>
CanAdmit == (nativeOpen \/ Fault = "native-admit") /\ ~pressure /\ ~hold /\ ~failed
            /\ ~reprobe /\ (initialized \/ Fault = "initial-admit")
Admit == /\ CanAdmit /\ admitted' = TRUE /\ fresh' = FALSE
         /\ UNCHANGED <<storage, cursor, scan, initialized, published, pressure,
                         hold, reprobe, cycles, failed, nativeOpen, allocationSafe,
                         holdReceipt, publicationFrozen, churned>>
\* Unlimited guest churn leaves the rolling cursor alone. Native reservation
\* authority permits allocation only from actually free blocks at that moment.
Mutate == /\ CanAdmit
          /\ \E b \in Blocks: storage' = [storage EXCEPT ![b] = 1-@]
          /\ churned' = (churned \/ cursor > 1)
          /\ fresh' = FALSE /\ admitted' = FALSE
          /\ UNCHANGED <<cursor, scan, initialized, published, pressure, hold,
                          reprobe, cycles, failed, nativeOpen, allocationSafe,
                          holdReceipt, publicationFrozen>>
Collect == /\ pressure /\ ~hold /\ ~reprobe /\ cycles < 2
           /\ storage' \in [Blocks -> {0,1}]
           /\ cycles' = cycles+1 /\ reprobe' = TRUE
           /\ cursor' = IF Fault = "stale-reprobe" THEN cursor ELSE 0
           /\ scan' = IF Fault = "stale-reprobe" THEN scan ELSE <<>>
           /\ fresh' = FALSE /\ admitted' = FALSE
           /\ UNCHANGED <<initialized, published, pressure, hold, failed,
                           nativeOpen, allocationSafe, holdReceipt,
                           publicationFrozen, churned>>
ObserveFailure == /\ ~failed /\ failed' = TRUE
                  /\ cursor' = 0 /\ scan' = <<>> /\ fresh' = FALSE /\ admitted' = FALSE
                  /\ UNCHANGED <<storage, initialized, published, pressure, hold,
                                  reprobe, cycles, nativeOpen, allocationSafe,
                                  holdReceipt, publicationFrozen, churned>>
NativeClose == /\ nativeOpen /\ nativeOpen' = FALSE /\ admitted' = FALSE
               /\ UNCHANGED <<storage, cursor, scan, initialized, published,
                               pressure, hold, reprobe, cycles, fresh, failed,
                               allocationSafe, holdReceipt, publicationFrozen, churned>>
Reserve == /\ allocationSafe
           /\ allocationSafe' = (Fault # "native-reserve"
                                 \/ (\E b \in Blocks: storage[b] = 1))
           /\ UNCHANGED <<storage, cursor, scan, initialized, published, pressure,
                           hold, reprobe, cycles, failed, admitted, nativeOpen,
                           fresh, holdReceipt, publicationFrozen, churned>>
ScanStep == Batch \/ Finish
Next == Start \/ ScanStep \/ Admit \/ Mutate \/ Collect \/ ObserveFailure
        \/ NativeClose \/ Reserve
Spec == Init /\ [][Next]_vars
NativeReservation == allocationSafe
NativeAdmission == admitted => nativeOpen
FirstObservation == admitted => initialized
NoUnsafeAdmission == admitted => ~pressure /\ ~hold /\ ~reprobe /\ ~failed
HoldRetained == holdReceipt => hold
FrozenPublication == fresh /\ publicationFrozen => published = storage
NoRollingChurnWitness == ~(fresh /\ churned /\ ~publicationFrozen)
\* Under a clear policy with no GC or observation failure, even unlimited
\* mutator steps cannot starve a weakly-fair bounded scan.
ChurnSpec == Init /\ [][Start \/ ScanStep \/ Mutate \/ Admit]_vars
             /\ WF_vars(Start) /\ WF_vars(ScanStep)
ScanCompletes == [](cursor > 0 ~> fresh)
=============================================================================
