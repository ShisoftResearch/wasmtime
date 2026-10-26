--------------------------- MODULE CaptureInventory ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Scenario, Maintenance, Fault
ASSUME Scenario \in {"normal","object_only","undo_only","omitted_object_only","omitted_undo_only","pending","abandoned","resolved","missing_anchor",
  "reused_anchor","nonzero_genesis","unknown_stream","missing_genesis_object",
  "missing_genesis_undo","missing_closed_object","missing_closed_undo",
  "overflow_object","overflow_undo","overflow_closed_log","bad_scope","missing_newest",
  "missing_layout","missing_pgc","genesis_cut"}
ASSUME Maintenance \in {"pgc","control","carrier","copy"}
ASSUME Fault \in {"none","OmitUnchanged","DropRegion","ForgeGenesis","RegressCut",
  "SkipPending","GenesisCoverage","TrimGenesis","DropGenesisObject","DropGenesisUndo",
  "DropClosedObject","DropClosedUndo","RegressFloor","WrapSuccessor","MaintenanceCut",
  "DropLayouts","DropPgc","TreatUnknownAsNew","IgnoreAnchor","IgnoreScope",
  "ChooseOldSeal","AcceptBadContract","ObjectFloorForUndo","ZeroClosedFloors","SkipRollback"}
Keys == {"a","b","c","r","m"}
Regions == {0,1}
Namespaces == {"object","undo"}
Role(k) == IF k \in {"a","b","c"} THEN "application" ELSE IF k = "r" THEN "relocation" ELSE Maintenance
CanCut(k) == Role(k) \in {"application","relocation"}
MaxSeq == 7
Scope(k) == IF k \in {"b","m","z"} THEN <<10,1>> ELSE <<9,0>>
Region(k) == Scope(k)[2]
IsGenesis(c) == c.mode \in {"none","anchor"}
Max(x) == IF x = {} THEN 0 ELSE CHOOSE m \in x : \A n \in x : n <= m
RawNext(x) == IF x = {} THEN 0 ELSE Max(x)+1
Floor(o,u) == [n \in Namespaces |-> IF n = "object" THEN o ELSE u]
Descriptor(mode,scope,cut,log,obj,undo,anchor,gen) == [mode |-> mode, scope |-> scope,
  cut |-> cut, nextLog |-> log, data |-> Floor(obj,undo), anchor |-> anchor, gen |-> gen]
Base(k,e) == CASE k = "a" -> Descriptor("empty",Scope(k),2,3,5,6,60,0)
  [] k = "b" /\ e < 3 -> Descriptor("none",Scope(k),0,0,2,3,99,0)
  [] k = "b" -> Descriptor("empty",Scope(k),0,1,3,4,50,1)
  [] k = "c" -> Descriptor("anchor",Scope(k),0,1,0,1,20,0)
  [] k = "r" -> Descriptor("retained",Scope(k),0,1,1,0,30,0)
  [] OTHER -> Descriptor("retained",Scope(k),0,1,2,0,40,0)
BadObject(k,e) == (k = "b" /\ (Fault = "DropGenesisObject" \/ Scenario = "missing_genesis_object"))
  \/ (k = "a" /\ (Fault = "DropClosedObject" \/ Scenario = "missing_closed_object"))
BadUndo(k,e) == (k = "b" /\ (Fault = "DropGenesisUndo" \/ Scenario = "missing_genesis_undo"))
  \/ (k = "a" /\ (Fault = "DropClosedUndo" \/ Scenario = "missing_closed_undo"))
Desc(k,e) == IF e = 1 THEN Base(k,e) ELSE
  LET original == Base(k,e)
      data == IF BadObject(k,e) THEN [n \in {"undo"} |-> original.data[n]]
        ELSE IF BadUndo(k,e) THEN [n \in {"object"} |-> original.data[n]] ELSE original.data
  IN [original EXCEPT !.data = IF Fault = "RegressFloor" /\ k = "a" THEN Floor(0,0)
      ELSE IF Scenario = "overflow_object" /\ k = "b" THEN Floor(MaxSeq,3)
      ELSE IF Scenario = "overflow_undo" /\ k = "b" THEN Floor(2,MaxSeq) ELSE data,
    !.scope = IF Scenario = "bad_scope" /\ k = "b" THEN <<11,1>> ELSE @,
    !.mode = IF Fault = "ForgeGenesis" /\ k = "a" THEN "none" ELSE @,
    !.cut = IF Fault = "RegressCut" /\ k = "a" THEN 1
       ELSE IF Scenario = "overflow_closed_log" /\ k = "a" THEN MaxSeq ELSE @,
    !.nextLog = IF Fault = "ForgeGenesis" /\ k = "a" THEN 0
       ELSE IF Fault = "RegressCut" /\ k = "a" THEN 2
       ELSE IF Scenario = "overflow_closed_log" /\ k = "a" THEN 0 ELSE @]
ContractKeys(e) == IF e > 1 /\ Fault = "OmitUnchanged" THEN Keys \ {"a"}
  ELSE IF e > 1 /\ Scenario \in {"omitted_object_only","omitted_undo_only"} THEN Keys \ {"b"}
  ELSE IF e > 1 /\ Fault = "DropRegion" THEN {k \in Keys : Region(k) = 0} ELSE Keys
ContractRegions(e) == IF e > 1 /\ Fault = "DropRegion" THEN {0} ELSE Regions
Contract(e) == [k \in ContractKeys(e) |-> Desc(k,e)]
Permissions(e) == {"a","r"} \cup (IF e = 3 THEN {"b"} ELSE {})
  \cup (IF e > 1 /\ (Fault = "GenesisCoverage" \/ Scenario = "genesis_cut") THEN {"c"} ELSE {})
  \cup (IF e > 1 /\ Fault = "MaintenanceCut" THEN {"m"} ELSE {})
Direct == Scenario \in {"omitted_object_only","omitted_undo_only","missing_anchor","reused_anchor","nonzero_genesis","unknown_stream",
  "missing_genesis_object","missing_genesis_undo","missing_closed_object","missing_closed_undo",
  "overflow_object","overflow_undo","overflow_closed_log","bad_scope","missing_newest","missing_layout","missing_pgc","genesis_cut"}
Malformed == Direct /\ Scenario \notin {"overflow_object","overflow_undo"}
DataValue(c,n) == IF n \in DOMAIN c.data THEN c.data[n] ELSE 0
Shape(c) == /\ c.scope \in {<<9,0>>,<<10,1>>} /\ DOMAIN c.data = Namespaces
  /\ c.nextLog \in 0..MaxSeq /\ \A n \in DOMAIN c.data : c.data[n] \in 0..MaxSeq
  /\ CASE c.mode = "none" -> c.nextLog = 0
       [] c.mode = "anchor" -> c.nextLog > 0
       [] c.mode = "empty" -> c.cut < MaxSeq /\ c.nextLog = c.cut+1
       [] OTHER -> c.mode = "retained"
VARIABLE s
vars == <<s>>
InitLogs == [k \in Keys |-> IF k = "c" /\ Scenario = "nonzero_genesis" THEN {1}
  ELSE IF k = "c" /\ Scenario = "missing_anchor" THEN {}
  ELSE IF k = "m" /\ Scenario = "missing_pgc" THEN {}
  ELSE IF k \in {"c","r","m"} THEN {0} ELSE {}]
InitObjects == [k \in Keys |-> IF k = "b" /\ Scenario = "overflow_object" THEN 0..6
  ELSE IF k = "b" /\ Scenario \in {"undo_only","omitted_undo_only"} THEN {}
  ELSE IF k \in {"b","m"} THEN {0,1} ELSE IF k = "r" THEN {0} ELSE {}]
InitUndo == [k \in Keys |-> IF k = "b" /\ Scenario = "overflow_undo" THEN 0..6
  ELSE IF k = "b" /\ Scenario \in {"object_only","omitted_object_only"} THEN {}
  ELSE IF k = "b" THEN {0,1,2} ELSE IF k = "c" THEN {0} ELSE {}]
Init == s = [phase |-> IF Direct THEN "discover" ELSE "construct", pc |-> 0,
  seals |-> IF Direct THEN {1,2} ELSE {1}, published |-> {},
  observedAtPublish |-> [e \in {2,3} |-> {}],
  dataAtPublish |-> [e \in {2,3} |-> [k \in Keys |-> Floor(0,0)]],
  logs |-> InitLogs, objects |-> InitObjects, undo |-> InitUndo,
  generations |-> [k \in Keys |-> IF k = "c" /\ Scenario = "reused_anchor" THEN 1 ELSE 0],
  blocks |-> [k \in Keys |-> CASE k = "c" -> 20 [] k = "r" -> 30 [] k = "m" -> 40 [] OTHER -> 50],
  unknown |-> Scenario = "unknown_stream", bodyPresent |-> Scenario # "missing_newest",
  layouts |-> Scenario # "missing_layout", pgc |-> Scenario # "missing_pgc",
  pendingB |-> FALSE, pendingC |-> Scenario \in {"pending","abandoned"},
  committedB |-> FALSE, rolledBack |-> FALSE, unresolvedPublished |-> FALSE,
  removed |-> {"a"}, illegalDependencyRetire |-> FALSE,
  crashed |-> FALSE, selected |-> 0, semanticOK |-> FALSE,
  restored |-> [k \in Keys |-> <<0,0,0>>], appliedB |-> FALSE,
  allocation |-> <<0,0,0>>, allocationMade |-> FALSE,
  error |-> FALSE, admitted |-> FALSE, done |-> FALSE]
RawKeys == {k \in Keys : s.logs[k] # {} \/ s.objects[k] # {} \/ s.undo[k] # {}}
  \cup (IF s.unknown THEN {"z"} ELSE {})
Resolved == ~s.pendingB /\ ~s.pendingC
Capture2 == /\ s.phase = "construct" /\ s.pc = 0
  /\ LET accept == Resolved \/ Fault = "SkipPending"
     IN s' = [s EXCEPT !.seals = IF accept THEN @ \cup {2} ELSE @,
       !.published = IF accept THEN @ \cup {2} ELSE @,
       !.observedAtPublish[2] = RawKeys,
       !.dataAtPublish[2] = [k \in Keys |-> Floor(RawNext(s.objects[k]),RawNext(s.undo[k]))],
       !.unresolvedPublished = @ \/ (accept /\ ~Resolved), !.pc = 1,
       !.error = ~accept, !.done = ~accept, !.phase = IF accept THEN @ ELSE "done"]
FirstAppend == /\ s.phase = "construct" /\ s.pc = 1
  /\ LET c == Contract(Max(s.seals))["b"]
         log == Max({c.nextLog,RawNext(s.logs["b"])})
         obj == Max({DataValue(c,"object"),RawNext(s.objects["b"])})
         undo == Max({DataValue(c,"undo"),RawNext(s.undo["b"])})
     IN /\ log < MaxSeq /\ obj < MaxSeq /\ undo < MaxSeq
        /\ s' = [s EXCEPT !.logs["b"] = @ \cup {log}, !.objects["b"] = @ \cup {obj}, !.undo["b"] = @ \cup {undo},
             !.generations["b"] = 1, !.pendingB = TRUE, !.pc = 2]
CommitOrdinary == /\ s.phase = "construct" /\ s.pc = 2
  /\ s' = [s EXCEPT !.pendingB = FALSE, !.committedB = TRUE, !.pc = 3]
Capture3 ==
  /\ s.phase = "construct" /\ (s.pc = 3 \/ (Fault = "SkipPending" /\ s.pc = 2))
  /\ s' = [s EXCEPT !.seals = @ \cup {3}, !.published = @ \cup {3},
       !.observedAtPublish[3] = RawKeys,
       !.dataAtPublish[3] = [k \in Keys |-> Floor(RawNext(s.objects[k]),RawNext(s.undo[k]))],
       !.unresolvedPublished = @ \/ ~Resolved, !.pc = 4]
RetireOld == /\ s.phase = "construct" /\ s.pc = 4
  /\ s' = [s EXCEPT !.seals = {3}, !.logs["b"] = {}, !.objects["b"] = {}, !.undo["b"] = {},
       !.logs["c"] = IF Fault = "TrimGenesis" THEN {} ELSE @,
       !.removed = @ \cup {"b"} \cup (IF Fault = "TrimGenesis" THEN {"c"} ELSE {}),
       !.layouts = Fault # "DropLayouts", !.pgc = Fault # "DropPgc",
       !.illegalDependencyRetire = Fault \in {"DropLayouts","DropPgc"}, !.pc = 5]
StartRead == /\ s.phase = "construct" /\ s.pc = 5
  /\ s' = [s EXCEPT !.phase = "discover"]
Discover == /\ s.phase = "discover"
  /\ s' = [s EXCEPT !.selected = IF Fault = "ChooseOldSeal" /\ 1 \in s.seals THEN 1 ELSE Max(s.seals),
       !.phase = "validate"]
Continuous(logs) == logs = {} \/ logs = 0..Max(logs)
MinTailOK(k,c) == LET tail == {q \in s.logs[k] : q > c.cut}
  IN /\ (tail = {} \/ tail = c.nextLog..Max(tail))
     /\ (c.cut \in s.logs[k] => s.blocks[k] = c.anchor /\ s.generations[k] = c.gen)
ReaderStreamOK(k,c) ==
  /\ Shape(c) /\ c.scope = Scope(k)
  /\ CASE c.mode = "none" -> Continuous(s.logs[k])
       [] c.mode = "anchor" -> s.logs[k] # {} /\ Continuous(s.logs[k])
           /\ s.blocks[k] = c.anchor /\ s.generations[k] = c.gen
       [] c.mode = "retained" -> 0 \in s.logs[k] /\ Continuous(s.logs[k])
           /\ s.blocks[k] = c.anchor /\ s.generations[k] = c.gen
       [] OTHER -> s.logs[k] = {} \/ MinTailOK(k,c)
ReaderInventoryOK(e) == ContractRegions(e) = Regions /\ RawKeys \subseteq DOMAIN Contract(e)
ReaderStreamsOK(e) == \A k \in DOMAIN Contract(e) : ReaderStreamOK(k,Contract(e)[k])
ReaderValid(e) == /\ (e # 2 \/ s.bodyPresent) /\ s.layouts /\ s.pgc
  /\ ReaderInventoryOK(e) /\ ReaderStreamsOK(e)
  /\ \A k \in Permissions(e) : k \in DOMAIN Contract(e) /\ CanCut(k) /\ ~IsGenesis(Contract(e)[k])
Validate == /\ s.phase = "validate"
  /\ LET valid == IF Fault = "AcceptBadContract" THEN TRUE
       ELSE IF Fault = "TreatUnknownAsNew" THEN ReaderStreamsOK(s.selected) /\ s.layouts /\ s.pgc
       ELSE IF Fault = "IgnoreAnchor" THEN ReaderInventoryOK(s.selected) /\ s.layouts /\ s.pgc
       ELSE IF Fault = "IgnoreScope" THEN ReaderInventoryOK(s.selected)
       ELSE ReaderValid(s.selected)
     IN s' = [s EXCEPT !.semanticOK = valid, !.phase = IF valid THEN "rollback" ELSE "done",
       !.error = ~valid, !.done = ~valid]
Rollback == /\ s.phase = "rollback"
  /\ s' = [s EXCEPT !.rolledBack = s.pendingB \/ s.pendingC,
       !.pendingB = IF Fault = "SkipRollback" THEN @ ELSE FALSE,
       !.pendingC = IF Fault = "SkipRollback" THEN @ ELSE FALSE,
       !.phase = "restore"]
RestoreValue(k) == LET c == Contract(s.selected)[k]
  IN <<Max({c.nextLog,RawNext(s.logs[k])}),
       Max({DataValue(c,"object"),RawNext(s.objects[k])}),
       Max({DataValue(c,"undo"),RawNext(s.undo[k])})>>
Restore == /\ s.phase = "restore"
  /\ s' = [s EXCEPT !.restored = [k \in DOMAIN Contract(s.selected) |->
       IF Fault = "ObjectFloorForUndo" /\ k = "b"
          THEN <<RestoreValue(k)[1],RestoreValue(k)[2],RestoreValue(k)[2]>>
       ELSE IF Fault = "ZeroClosedFloors" /\ Contract(s.selected)[k].mode = "empty" THEN <<0,0,0>>
       ELSE RestoreValue(k)], !.phase = "allocate"]
AllocateFuture == /\ s.phase = "allocate"
  /\ LET floor == s.restored["b"]
         overflow == \E i \in 1..3 : floor[i] >= MaxSeq
         actual == IF overflow /\ Fault = "WrapSuccessor" THEN <<0,0,0>> ELSE floor
     IN s' = [s EXCEPT !.error = overflow /\ Fault # "WrapSuccessor",
       !.allocation = actual, !.allocationMade = ~overflow \/ Fault = "WrapSuccessor",
       !.appliedB = Contract(s.selected)["b"].mode = "empty" \/ (0 \in s.logs["b"] /\ s.committedB),
       !.admitted = ~overflow \/ Fault = "WrapSuccessor",
       !.done = TRUE, !.phase = "done"]
Crash == /\ ~s.crashed /\ ~s.done
  /\ s' = [s EXCEPT !.crashed = TRUE, !.phase = "discover", !.selected = 0,
       !.semanticOK = FALSE, !.restored = [k \in Keys |-> <<0,0,0>>],
       !.allocationMade = FALSE, !.allocation = <<0,0,0>>, !.appliedB = FALSE,
       !.admitted = FALSE]
Step == Capture2 \/ FirstAppend \/ CommitOrdinary \/ Capture3 \/ RetireOld \/ StartRead
  \/ Discover \/ Validate \/ Rollback \/ Restore \/ AllocateFuture
Spec == Init /\ [][Step \/ Crash]_vars
FairSpec == Spec /\ WF_vars(Step)
EventuallyComplete == <>s.done
TypeOK == /\ s.pc \in 0..5 /\ s.seals \subseteq 1..3 /\ s.seals # {}
  /\ s.selected \in 0..3 /\ s.published \subseteq {2,3}
WriterInventoryComplete == \A e \in s.published :
  DOMAIN Contract(e) = DOMAIN Contract(e-1) \cup s.observedAtPublish[e]
WriterRegionInventoryComplete == \A e \in s.published : ContractRegions(e) = Regions
WriterPairedFloorsPresent == \A e \in s.published : \A k \in DOMAIN Contract(e) : DOMAIN Contract(e)[k].data = Namespaces
WriterFloorsNonRegressing == \A e \in s.published : \A k \in DOMAIN Contract(e) :
  \A n \in Namespaces : DataValue(Contract(e)[k],n) >= DataValue(Contract(e-1)[k],n)
WriterPairedFloorsExact == \A e \in s.published : \A k \in DOMAIN Contract(e) :
  \A n \in Namespaces : DataValue(Contract(e)[k],n) = Max({DataValue(Contract(e-1)[k],n),s.dataAtPublish[e][k][n]})
WriterCutsNonRegressing == \A e \in s.published : \A k \in DOMAIN Contract(e) :
  ~IsGenesis(Contract(e-1)[k]) => ~IsGenesis(Contract(e)[k]) /\ Contract(e)[k].cut >= Contract(e-1)[k].cut
WriterCaptureResolved == ~s.unresolvedPublished
ClosedRequiresCommittedLP == 3 \in s.published => s.committedB
GenesisHasNoPrefixAuthority == \A e \in s.published : \A k \in DOMAIN Contract(e) : IsGenesis(Contract(e)[k]) => k \notin Permissions(e)
MaintenanceHasNoCutAuthority == \A e \in s.published : \A k \in Permissions(e) : CanCut(k)
GenesisHistoryRetained == "c" \notin s.removed
PinnedDependenciesRetained == ~s.illegalDependencyRetire
NewestSealSelected == s.selected # 0 => s.selected = Max(s.seals)
AdmissionRequiresValidContract == s.admitted => s.semanticOK /\ ReaderValid(s.selected)
ReaderPhysicalInventoryCovered == s.admitted => RawKeys \subseteq DOMAIN Contract(s.selected)
ReaderSemanticInventoryCovered == s.semanticOK => RawKeys \subseteq DOMAIN Contract(s.selected)
ReaderExactGenesisAnchor == s.admitted => ReaderStreamOK("c",Contract(s.selected)["c"])
RestoredPairedFloorsExact == s.phase \in {"allocate","done"} /\ s.semanticOK =>
  \A k \in DOMAIN Contract(s.selected) : s.restored[k] = RestoreValue(k)
NoAllocationBeforeCheckedSuccessor == s.allocationMade => \A i \in 1..3 : s.restored["b"][i] < MaxSeq
NoDataSequenceAlias == s.allocationMade => s.allocation[2] \notin s.objects["b"] /\ s.allocation[3] \notin s.undo["b"]
NoUnresolvedUndoAdmission == s.admitted => ~s.pendingB /\ ~s.pendingC
OrdinaryCommitProofPreserved == s.admitted => s.appliedB = s.committedB
MalformedRejected == Malformed /\ s.done => s.error /\ ~s.admitted
ErrorNeverAdmits == s.error => ~s.admitted
NoBeforeSealFirstCommitWitness == ~(s.done /\ s.admitted /\ s.crashed /\ s.selected = 2 /\ s.committedB /\ s.generations["b"] = 1)
NoProvisionalRollbackWitness == ~(s.done /\ s.admitted /\ s.selected = 2 /\ s.rolledBack /\ ~s.appliedB /\ s.logs["b"] = {0})
NoRepeatedSealInventoryWitness == ~(s.done /\ s.admitted /\ s.seals = {3} /\ DOMAIN Contract(3) = Keys /\ "a" \notin RawKeys)
NoGenesisToClosedWitness == ~(s.done /\ s.admitted /\ s.selected = 3 /\ Contract(2)["b"].mode = "none" /\ Contract(3)["b"].mode = "empty")
NoPairedEmptyFloorsWitness == ~(s.done /\ s.admitted /\ s.selected = 3 /\ s.restored["a"] = <<3,5,6>> /\ s.restored["b"] = <<1,3,4>>)
NoDataOnlyGenesisWitness == ~(s.done /\ s.admitted /\ s.selected = 1 /\ s.logs["b"] = {} /\ s.restored["b"] = <<0,2,3>>)
NoEmptyGenesisAnchorWitness == ~(s.done /\ s.admitted /\ s.logs["c"] = {0} /\ s.blocks["c"] = 20 /\ s.generations["c"] = 0)
NoOverflowRejectionWitness == ~(Scenario = "overflow_object" /\ s.done /\ s.error /\ ~s.allocationMade)
NoMissingAnchorRejectionWitness == ~(Scenario = "missing_anchor" /\ s.done /\ s.error /\ s.selected = 2)
=============================================================================
