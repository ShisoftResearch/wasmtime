-------------------------- MODULE AuthorityViews --------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none","PrepareMakesVisible","ReplaceHeldGuard",
                  "SnapshotReadsWinner","RefreshBypassesPermission"}
VARIABLES pc, current, local, guard, snapshot, workspace, durable, retired,
          crashed, recovering, permit, read, expected, readPermit
vars == <<pc,current,local,guard,snapshot,workspace,durable,retired,crashed,
          recovering,permit,read,expected,readPermit>>
Init == /\ pc = 0 /\ current = 1 /\ local = 1 /\ guard = 1
  /\ snapshot = 1 /\ workspace = 2 /\ durable = {1} /\ retired = {}
  /\ crashed = FALSE /\ recovering = FALSE /\ permit = TRUE
  /\ read = 0 /\ expected = 0 /\ readPermit = TRUE
Prepare ==
  /\ pc = 0 /\ pc' = 1
  /\ current' = IF Fault = "PrepareMakesVisible" THEN 2 ELSE current
  /\ UNCHANGED <<local,guard,snapshot,workspace,durable,retired,crashed,
                 recovering,permit,read,expected,readPermit>>
Persist ==
  /\ pc = 1 /\ pc' = 2 /\ durable' = durable \cup {2}
  /\ UNCHANGED <<current,local,guard,snapshot,workspace,retired,crashed,
                 recovering,permit,read,expected,readPermit>>
Publish ==
  /\ pc = 2 /\ 2 \in durable /\ pc' = 3 /\ current' = 2
  /\ guard' = IF Fault = "ReplaceHeldGuard" /\ guard # 0 THEN 2 ELSE guard
  /\ UNCHANGED <<local,snapshot,workspace,durable,retired,crashed,
                 recovering,permit,read,expected,readPermit>>
Resolve ==
  /\ pc = 3 /\ pc' = 4 /\ local' = current
  /\ UNCHANGED <<current,guard,snapshot,workspace,durable,retired,crashed,
                 recovering,permit,read,expected,readPermit>>
ReadCurrent ==
  /\ pc = 4 /\ pc' = 5 /\ read' = current /\ expected' = 2 /\ readPermit' = permit
  /\ UNCHANGED <<current,local,guard,snapshot,workspace,durable,retired,
                 crashed,recovering,permit>>
ReadSnapshot ==
  /\ pc = 5 /\ pc' = 6 /\ expected' = 1 /\ readPermit' = permit
  /\ read' = IF Fault = "SnapshotReadsWinner" THEN current ELSE snapshot
  /\ UNCHANGED <<current,local,guard,snapshot,workspace,durable,retired,
                 crashed,recovering,permit>>
Release ==
  /\ pc >= 6 /\ (guard # 0 \/ snapshot # 0 \/ workspace # 0)
  /\ guard' = 0 /\ snapshot' = 0 /\ workspace' = 0
  /\ UNCHANGED <<pc,current,local,durable,retired,crashed,recovering,permit,
                 read,expected,readPermit>>
Retire ==
  /\ current = 2 /\ guard = 0 /\ snapshot = 0 /\ 1 \notin retired
  /\ retired' = {1}
  /\ UNCHANGED <<pc,current,local,guard,snapshot,workspace,durable,crashed,
                 recovering,permit,read,expected,readPermit>>
Revoke ==
  /\ pc = 6 /\ guard = 0 /\ snapshot = 0 /\ pc' = 7 /\ permit' = FALSE
  /\ UNCHANGED <<current,local,guard,snapshot,workspace,durable,retired,crashed,recovering,
                 read,expected,readPermit>>
DeniedRead ==
  /\ pc = 7 /\ pc' = 8 /\ readPermit' = permit
  /\ read' = IF Fault = "RefreshBypassesPermission" THEN current ELSE 0
  /\ expected' = 0
  /\ UNCHANGED <<current,local,guard,snapshot,workspace,durable,retired,
                 crashed,recovering,permit>>
Crash ==
  /\ ~crashed /\ crashed' = TRUE /\ recovering' = TRUE /\ pc' = 8
  /\ guard' = 0 /\ snapshot' = 0 /\ workspace' = 0 /\ permit' = FALSE
  /\ local' = 0 /\ read' = 0 /\ expected' = 0 /\ readPermit' = FALSE
  /\ UNCHANGED <<current,durable,retired>>
Recover ==
  /\ recovering /\ recovering' = FALSE /\ local' = current
  /\ UNCHANGED <<pc,current,guard,snapshot,workspace,durable,retired,crashed,
                 permit,read,expected,readPermit>>
Next == Prepare \/ Persist \/ Publish \/ Resolve \/ ReadCurrent \/ ReadSnapshot
  \/ Release \/ Retire \/ Revoke \/ DeniedRead \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(Prepare) /\ WF_vars(Persist) /\ WF_vars(Publish)
  /\ WF_vars(Resolve) /\ WF_vars(ReadCurrent) /\ WF_vars(ReadSnapshot)
  /\ WF_vars(Release) /\ WF_vars(Retire) /\ WF_vars(Revoke)
  /\ WF_vars(DeniedRead) /\ WF_vars(Recover)
TypeOK == /\ pc \in 0..8 /\ current \in 1..2 /\ local \in 0..2
  /\ guard \in 0..2 /\ snapshot \in {0,1} /\ workspace \in {0,2}
  /\ durable \subseteq {1,2} /\ retired \subseteq {1}
  /\ crashed \in BOOLEAN /\ recovering \in BOOLEAN /\ permit \in BOOLEAN
  /\ read \in 0..2 /\ expected \in 0..2 /\ readPermit \in BOOLEAN
PreparedInvisible == pc < 3 /\ ~crashed => current = 1
AuthorityDurable == current \in durable /\ current \notin retired
OldGuardImmutable == guard \in {0,1}
PinnedPredecessorReadable == guard = 1 \/ snapshot = 1 => 1 \notin retired
ReadVersionExact == read = expected
ReadHasPermission == read # 0 => readPermit
ProcessPinsDiscarded == crashed => guard = 0 /\ snapshot = 0 /\ workspace = 0 /\ ~permit
EventuallySettled == <>(pc = 8 /\ ~recovering /\ local = current /\ guard = 0 /\ snapshot = 0)
NoHeldOldGuardAtNewHead == ~(current = 2 /\ guard = 1 /\ snapshot = 1)
NoLostAckWitness == ~(crashed /\ current = 2 /\ local = 2)
=============================================================================
