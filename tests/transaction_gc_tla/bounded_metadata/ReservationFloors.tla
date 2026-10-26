------------------------- MODULE ReservationFloors -------------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANT Fault
ASSUME Fault \in {"none", "EvictBurnedFloor", "RebaseDropsAbsentFloor",
  "CrashBeforeReservationDurable", "AckLossReusesToken", "LiveMaxIsFrontier",
  "CheckpointDropsBurnedFloor"}
Keys == {1,17}
Max(a,b) == IF a > b THEN a ELSE b
Base == [k \in Keys |-> IF k = 1 THEN 1 ELSE 0]
VARIABLES step, phase, known, journal, blockHistory, returned, committed,
  candidate, candidateKey, lost, crashed, cursor, frontier, evicted, rebased,
  floorCheckpoint, cpImage, cpState, everBurn
oldvars == <<step,phase,known,journal,blockHistory,returned,committed,candidate,
  candidateKey,lost,crashed,cursor,frontier,evicted,rebased>>
extra == <<floorCheckpoint,cpImage,cpState,everBurn>>
vars == <<oldvars,extra>>
Durable(k) == Max(journal[k],floorCheckpoint[k])
Init == /\ step = 0 /\ phase = "idle" /\ known = Base /\ journal = Base
  /\ blockHistory = <<>> /\ returned = <<>> /\ committed = Base
  /\ candidate = 0 /\ candidateKey = 17 /\ lost = FALSE /\ crashed = FALSE
  /\ cursor = 0 /\ frontier = 17 /\ evicted = FALSE /\ rebased = FALSE
  /\ floorCheckpoint = Base /\ cpImage = Base /\ cpState = 0 /\ everBurn = Base
RequestedKey == IF step = 0 THEN 17 ELSE 1
BeginReservation ==
  /\ phase = "idle" /\ step < 3 /\ known[RequestedKey] < 5
  /\ candidateKey' = RequestedKey /\ candidate' = known[RequestedKey]+1
  /\ phase' = "appended"
  /\ UNCHANGED <<step,known,journal,blockHistory,returned,committed,lost,
    crashed,cursor,frontier,evicted,rebased>>
FenceAuthority ==
  /\ phase = "appended" /\ phase' = "fenced"
  /\ journal' = [journal EXCEPT ![candidateKey] = Max(@,candidate)]
  /\ known' = [known EXCEPT ![candidateKey] = Max(@,candidate)]
  /\ blockHistory' = Append(blockHistory,<<candidateKey,candidate>>)
  /\ UNCHANGED <<step,returned,committed,candidate,candidateKey,lost,
    crashed,cursor,frontier,evicted,rebased>>
Deliver ==
  /\ phase = "fenced" \/ (phase = "appended" /\ Fault = "CrashBeforeReservationDurable")
  /\ returned' = Append(returned,<<candidateKey,candidate>>)
  /\ phase' = "active"
  /\ UNCHANGED <<step,known,journal,blockHistory,committed,candidate,
    candidateKey,lost,crashed,cursor,frontier,evicted,rebased>>
LostAcknowledgement ==
  /\ phase = "fenced" /\ candidateKey = 17 /\ ~lost
  /\ lost' = TRUE /\ phase' = "unknown"
  /\ UNCHANGED <<step,known,journal,blockHistory,returned,committed,candidate,
    candidateKey,crashed,cursor,frontier,evicted,rebased>>
Rediscover ==
  /\ phase = "unknown" /\ phase' = "idle"
  /\ known' = IF Fault = "AckLossReusesToken" THEN Base ELSE [k \in Keys |-> Durable(k)]
  /\ UNCHANGED <<step,journal,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,cursor,frontier,evicted,rebased>>
TerminalTransaction ==
  /\ phase = "active" /\ step' = step+1 /\ phase' = "idle"
  /\ committed' = IF step = 2 THEN [committed EXCEPT ![1] = candidate] ELSE committed
  /\ UNCHANGED <<known,journal,blockHistory,returned,candidate,candidateKey,
    lost,crashed,cursor,frontier,evicted,rebased>>
EvictFloorCache ==
  /\ phase = "idle" /\ step >= 1 /\ ~evicted /\ evicted' = TRUE
  /\ known' = IF Fault = "EvictBurnedFloor" THEN [known EXCEPT ![17] = 0] ELSE known
  /\ UNCHANGED <<step,phase,journal,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,cursor,frontier,rebased>>
RebaseDerivedIndex ==
  /\ phase = "idle" /\ step >= 1 /\ ~rebased /\ rebased' = TRUE
  /\ known' = IF Fault = "RebaseDropsAbsentFloor" THEN [known EXCEPT ![17] = 0] ELSE known
  /\ frontier' = IF Fault = "LiveMaxIsFrontier" THEN 1 ELSE frontier
  /\ UNCHANGED <<step,phase,journal,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,cursor,evicted>>
Crash ==
  /\ ~crashed /\ crashed' = TRUE /\ phase' = "recovery"
  /\ known' = Base /\ cursor' = 0
  /\ candidate' = 0 /\ candidateKey' = 17
  /\ UNCHANGED <<step,journal,blockHistory,returned,committed,
    lost,frontier,evicted,rebased>>
RecoverKey ==
  /\ phase = "recovery" /\ cursor < 2 /\ cursor' = cursor+1
  /\ known' = [known EXCEPT ![IF cursor = 0 THEN 1 ELSE 17] = Durable(IF cursor = 0 THEN 1 ELSE 17)]
  /\ UNCHANGED <<step,phase,journal,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,frontier,evicted,rebased>>
RecoverDone ==
  /\ phase = "recovery" /\ cursor = 2 /\ phase' = "idle"
  /\ UNCHANGED <<step,known,journal,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,cursor,frontier,evicted,rebased>>
CompleteFence ==
  /\ FenceAuthority
  /\ everBurn' = [everBurn EXCEPT ![candidateKey] = Max(@,candidate)]
  /\ UNCHANGED <<floorCheckpoint,cpImage,cpState>>
CrashWithStages ==
  /\ Crash
  /\ cpState' = IF cpState \in {1,2} THEN 0 ELSE cpState
  /\ cpImage' = IF cpState \in {1,2} THEN Base ELSE cpImage
  /\ UNCHANGED <<floorCheckpoint,everBurn>>
CPCapture ==
  /\ phase = "idle" /\ step >= 1 /\ cpState = 0 /\ cpState' = 1
  /\ cpImage' = [k \in Keys |-> Durable(k)]
  /\ UNCHANGED <<oldvars,floorCheckpoint,everBurn>>
CPFlush ==
  /\ cpState = 1 /\ cpState' = 2
  /\ UNCHANGED <<oldvars,floorCheckpoint,cpImage,everBurn>>
CPLP ==
  /\ cpState = 2 /\ cpState' = 3
  /\ floorCheckpoint' = IF Fault = "CheckpointDropsBurnedFloor"
                         THEN [cpImage EXCEPT ![17] = 0] ELSE cpImage
  /\ UNCHANGED <<oldvars,cpImage,everBurn>>
RetireCoveredJournal ==
  /\ cpState = 3 /\ cpState' = 4
  /\ journal' = [k \in Keys |-> IF journal[k] <= cpImage[k] THEN Base[k] ELSE journal[k]]
  /\ UNCHANGED <<step,phase,known,blockHistory,returned,committed,candidate,
    candidateKey,lost,crashed,cursor,frontier,evicted,rebased,floorCheckpoint,cpImage,everBurn>>
Normal == BeginReservation \/ Deliver \/ LostAcknowledgement \/ Rediscover
  \/ TerminalTransaction \/ EvictFloorCache \/ RebaseDerivedIndex
  \/ RecoverKey \/ RecoverDone
Next == (Normal /\ UNCHANGED extra) \/ CompleteFence \/ CrashWithStages
  \/ CPCapture \/ CPFlush \/ CPLP \/ RetireCoveredJournal
Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ WF_vars(BeginReservation /\ UNCHANGED extra)
  /\ WF_vars(CompleteFence) /\ WF_vars(Deliver /\ UNCHANGED extra)
  /\ WF_vars(Rediscover /\ UNCHANGED extra)
  /\ WF_vars(TerminalTransaction /\ UNCHANGED extra)
  /\ WF_vars(RecoverKey /\ UNCHANGED extra) /\ WF_vars(RecoverDone /\ UNCHANGED extra)
  /\ WF_vars(CPCapture) /\ WF_vars(CPFlush) /\ WF_vars(CPLP) /\ WF_vars(RetireCoveredJournal)
TypeOK == /\ step \in 0..3 /\ phase \in {"idle","appended","fenced","active","unknown","recovery"}
  /\ known \in [Keys -> 0..5] /\ journal \in [Keys -> 0..5] /\ committed \in [Keys -> 0..5]
  /\ candidate \in 0..5 /\ candidateKey \in Keys /\ cursor \in 0..2
  /\ frontier \in {1,17} /\ evicted \in BOOLEAN /\ rebased \in BOOLEAN
  /\ lost \in BOOLEAN /\ crashed \in BOOLEAN
  /\ blockHistory \in Seq(Keys \X (1..5)) /\ returned \in Seq(Keys \X (1..5))
  /\ Len(blockHistory) <= 5 /\ Len(returned) <= 4
  /\ floorCheckpoint \in [Keys -> 0..5] /\ cpImage \in [Keys -> 0..5]
  /\ everBurn \in [Keys -> 0..5] /\ cpState \in 0..4
BurnedFloorPreserved == phase # "recovery" => \A k \in Keys : known[k] >= Durable(k)
ReturnedTokenDurable == \A i \in 1..Len(returned) : returned[i][2] <= Durable(returned[i][1])
ReservationBlocksUnique == Cardinality({blockHistory[i] : i \in 1..Len(blockHistory)}) = Len(blockHistory)
NoReturnedTokenReuse == Cardinality({returned[i] : i \in 1..Len(returned)}) = Len(returned)
IdentityFrontierPreserved == frontier >= 17
CommittedFloorsCovered == \A k \in Keys : committed[k] <= Durable(k)
DurableAuthorityCoversBurns == \A k \in Keys : Durable(k) >= everBurn[k]
EventuallyReservationsFinish == <>(step = 3 /\ cpState = 4)
NoAbsentBurnWitness == ~(step >= 1 /\ committed[17] = 0 /\ Durable(17) > 0)
NoCheckpointRetirementWitness == ~(cpState = 4 /\ journal[17] = 0 /\ floorCheckpoint[17] > 0)
NoAckLossRecoveryWitness == ~(lost /\ crashed /\ phase = "idle" /\ known = journal)
=============================================================================
