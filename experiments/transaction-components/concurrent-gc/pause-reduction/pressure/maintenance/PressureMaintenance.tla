------------------------ MODULE PressureMaintenance ------------------------
EXTENDS PressureSampling
Maintenance == /\ initialized /\ ~pressure /\ ~hold /\ ~failed /\ ~reprobe
               /\ \E b \in Blocks: storage' = [storage EXCEPT ![b] = 1-@]
               /\ cursor' = IF Fault="reset-clear-probe" THEN 0 ELSE cursor
               /\ scan' = IF Fault="reset-clear-probe" THEN <<>> ELSE scan
               /\ churned' = (churned \/ cursor>1)
               /\ fresh'=FALSE /\ admitted'=FALSE
               /\ UNCHANGED <<initialized,published,pressure,hold,reprobe,cycles,
                       failed,nativeOpen,allocationSafe,holdReceipt,publicationFrozen>>
MaintenanceSpec == Init /\ [][Next \/ Maintenance]_vars
MaintenanceProgress == Init /\ [][Start \/ ScanStep \/ Maintenance \/ Admit]_vars
                       /\ WF_vars(Start) /\ WF_vars(ScanStep)
NoClosedMaintenanceWitness == ~(fresh /\ churned /\ ~nativeOpen /\ ~publicationFrozen)
=============================================================================
