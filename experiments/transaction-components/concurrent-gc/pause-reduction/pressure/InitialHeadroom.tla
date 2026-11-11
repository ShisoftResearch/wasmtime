-------------------------- MODULE InitialHeadroom --------------------------
EXTENDS Naturals, Sequences, TLC
CONSTANT Fault
VARIABLES storage, cursor, scan, initialized, initialEvidence, published,
          pressure, failed, reprobe, hold, nativeOpen, admitted, freshWitness
vars == <<storage, cursor, scan, initialized, initialEvidence, published,
          pressure, failed, reprobe, hold, nativeOpen, admitted, freshWitness>>
Blocks == 1..4
Pressure(image) == \E r \in {1,2}: image[2*r-1]+image[2*r] = 0
CurrentWitness(lo, hi) ==
    \A r \in {1,2}: \E b \in {2*r-1, 2*r}:
        lo <= b /\ b <= hi /\ storage[b] = 1
Init == /\ storage \in [Blocks -> {0,1}] /\ nativeOpen \in BOOLEAN
        /\ cursor = 1 /\ scan = <<>> /\ published = <<>>
        /\ admitted = FALSE /\ freshWitness = FALSE
        /\ \E phase \in {"initial", "failed", "refresh", "hold"}:
            /\ initialized = (phase \in {"refresh", "hold"})
            /\ initialEvidence = initialized
            /\ failed = (phase = "failed")
            /\ reprobe = (phase = "refresh")
            /\ hold = (phase = "hold")
            /\ pressure = (phase \in {"refresh", "hold"})
Batch == \E width \in 1..3:
    LET next == cursor+width
        batch == [i \in 1..width |-> storage[cursor+i-1]]
        image == scan \o batch
        complete == next = 5
        strong == CurrentWitness(cursor, next-1)
        witness == IF Fault = "weak-witness"
                   THEN \E b \in cursor..(next-1): storage[b] = 1
                   ELSE strong
        eligible == ~initialized /\ ~failed /\ ~reprobe /\ ~hold /\ ~pressure
        grant == ~complete /\ witness
                 /\ (eligible \/ Fault = "restricted-witness")
    IN /\ cursor+width <= 5
       /\ cursor' = IF complete THEN 1 ELSE next
       /\ scan' = IF complete THEN <<>> ELSE image
       /\ initialized' = (initialized \/ complete \/ grant)
       /\ initialEvidence' = (initialEvidence \/ complete \/ (grant /\ strong))
       /\ published' = IF complete THEN image
                        ELSE IF grant /\ Fault = "partial-publication"
                             THEN image ELSE published
       /\ pressure' = IF complete THEN Pressure(image) ELSE pressure
       /\ failed' = IF complete THEN FALSE ELSE failed
       /\ reprobe' = IF complete THEN FALSE ELSE reprobe
       /\ hold' = IF complete THEN
                      IF reprobe THEN Pressure(image)
                      ELSE hold /\ image = published
                  ELSE hold
       /\ freshWitness' = grant /\ admitted' = FALSE
       /\ UNCHANGED <<storage, nativeOpen>>
CanAdmit == initialized /\ ~failed /\ ~reprobe /\ ~pressure /\ ~hold
            /\ (nativeOpen \/ Fault = "native-admit")
Admit == /\ CanAdmit /\ admitted' = TRUE
         /\ UNCHANGED <<storage, cursor, scan, initialized, initialEvidence,
                         published, pressure, failed, reprobe, hold, nativeOpen,
                         freshWitness>>
Guest == /\ CanAdmit
         /\ \E b \in Blocks: storage' = [storage EXCEPT ![b] = 1-@]
         /\ admitted' = FALSE /\ freshWitness' = FALSE
         /\ UNCHANGED <<cursor, scan, initialized, initialEvidence, published,
                         pressure, failed, reprobe, hold, nativeOpen>>
Fail == /\ ~failed /\ failed' = TRUE /\ cursor' = 1 /\ scan' = <<>>
        /\ admitted' = FALSE /\ freshWitness' = FALSE
        /\ UNCHANGED <<storage, initialized, initialEvidence, published,
                        pressure, reprobe, hold, nativeOpen>>
Refresh == /\ initialized /\ ~reprobe /\ ~hold
           /\ storage' \in [Blocks -> {0,1}]
           /\ reprobe' = TRUE /\ pressure' = TRUE /\ cursor' = 1 /\ scan' = <<>>
           /\ admitted' = FALSE /\ freshWitness' = FALSE
           /\ UNCHANGED <<initialized, initialEvidence, published,
                           failed, hold, nativeOpen>>
Next == Batch \/ Admit \/ Guest \/ Fail \/ Refresh
Spec == Init /\ [][Next]_vars
WitnessSound == freshWitness => ~Pressure(storage)
InitialEvidence == initialized => initialEvidence
InitialOnly == freshWitness => ~failed /\ ~reprobe /\ ~hold /\ ~pressure
CompletePublication == Len(published) \in {0,4}
NativeAdmission == admitted => nativeOpen
RestrictedAdmission == admitted => initialized /\ ~failed /\ ~reprobe /\ ~hold /\ ~pressure
NoPositiveWitness == ~freshWitness
=============================================================================
