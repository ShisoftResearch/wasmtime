--------------------------- MODULE EpochFloors ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none","EvictBurnedFloor","RebaseDropsAbsentFloor",
                  "LiveMaxIsFrontier","RecoverUnrecordedVolatileFloor"}
Keys == {1,17}
Base == [k \in Keys |-> IF k = 1 THEN 1 ELSE 0]
VARIABLES pc, floors, burned, durable, frontier, epoch, saved, active,
          evicted, rebased, pressure
vars == <<pc,floors,burned,durable,frontier,epoch,saved,active,evicted,rebased,pressure>>
Init == /\ pc = 0 /\ floors = Base /\ burned = Base /\ durable = Base
  /\ frontier = 17 /\ epoch = 0 /\ saved = Base /\ active = 0
  /\ evicted = FALSE /\ rebased = FALSE /\ pressure = FALSE
Reserve ==
  /\ pc \in {0,2,4} /\ epoch = 0
  /\ LET k == IF pc = 0 THEN 17 ELSE 1 IN
     /\ floors[k] < 3 /\ active' = floors[k]+1
     /\ floors' = [floors EXCEPT ![k] = @+1]
     /\ burned' = [burned EXCEPT ![k] = @+1]
  /\ pc' = pc+1
  /\ UNCHANGED <<durable,frontier,epoch,saved,evicted,rebased,pressure>>
AbortOrCommit ==
  /\ pc \in {1,3,5} /\ epoch = 0 /\ active' = 0 /\ pc' = pc+1
  /\ durable' = IF pc = 5 THEN [durable EXCEPT ![1] = active] ELSE durable
  /\ UNCHANGED <<floors,burned,frontier,epoch,saved,evicted,rebased,pressure>>
Evict ==
  /\ epoch = 0 /\ pc >= 2 /\ ~evicted /\ evicted' = TRUE
  /\ floors' = IF Fault = "EvictBurnedFloor" THEN [floors EXCEPT ![17] = 0] ELSE floors
  /\ UNCHANGED <<pc,burned,durable,frontier,epoch,saved,active,rebased,pressure>>
Rebase ==
  /\ epoch = 0 /\ pc >= 2 /\ ~rebased /\ rebased' = TRUE
  /\ floors' = IF Fault = "RebaseDropsAbsentFloor" THEN [floors EXCEPT ![17] = 0] ELSE floors
  /\ frontier' = IF Fault = "LiveMaxIsFrontier" THEN 1 ELSE frontier
  /\ UNCHANGED <<pc,burned,durable,epoch,saved,active,evicted,pressure>>
CrashAndReseed ==
  /\ epoch = 0 /\ epoch' = 1 /\ saved' = floors
  /\ floors' = IF Fault = "RecoverUnrecordedVolatileFloor" THEN floors ELSE durable
  /\ burned' = durable /\ active' = 0 /\ pc' = 6
  /\ UNCHANGED <<durable,frontier,evicted,rebased,pressure>>
RefuseOverflow ==
  /\ pc = 6 /\ floors[1] = 3 /\ ~pressure /\ pressure' = TRUE
  /\ UNCHANGED <<pc,floors,burned,durable,frontier,epoch,saved,active,evicted,rebased>>
Next == Reserve \/ AbortOrCommit \/ Evict \/ Rebase \/ CrashAndReseed \/ RefuseOverflow
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Reserve) /\ WF_vars(AbortOrCommit)
TypeOK == /\ pc \in 0..6 /\ floors \in [Keys -> 0..3] /\ burned \in [Keys -> 0..3]
  /\ durable \in [Keys -> 0..3] /\ saved \in [Keys -> 0..3]
  /\ frontier \in {1,17} /\ epoch \in 0..1 /\ active \in 0..3
  /\ evicted \in BOOLEAN /\ rebased \in BOOLEAN /\ pressure \in BOOLEAN
EpochBurnsPreserved == \A k \in Keys : floors[k] >= burned[k]
RecordedCommittedMaxPreserved == \A k \in Keys : floors[k] >= durable[k]
RecoveryUsesRecordedOnly == epoch = 1 => floors = durable /\ active = 0
IdentityFrontierPreserved == frontier >= 17
BoundedFloorCells == Cardinality(DOMAIN floors) <= 2
EventuallyTerminal == <>(pc = 6)
NoVolatileResetWitness == ~(epoch = 1 /\ saved[17] > floors[17])
NoAbsentBurnWitness == ~(epoch = 0 /\ pc >= 2 /\ floors[17] = 1 /\ durable[17] = 0)
=============================================================================
