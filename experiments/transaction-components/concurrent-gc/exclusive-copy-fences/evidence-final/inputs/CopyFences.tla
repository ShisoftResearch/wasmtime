---------------------------- MODULE CopyFences ----------------------------
EXTENDS Naturals, FiniteSets, TLC

\* Exclusive, same-version raw copies; not concurrent preparation. A byte atom
\* is a persistence unit, NOT a whole record. Flush issuance, persistence,
\* readback, tail visibility, successful fence, LP, ack, and installation differ.
CONSTANTS Records, Length, ByteBudget, GroupLimit, PerIncrementFence, Backend, Fault
ASSUME /\ Records \in 1..2 /\ Length \in 1..3
       /\ ByteBudget \in 1..Length /\ GroupLimit \in 1..Records
       /\ PerIncrementFence \in BOOLEAN /\ Backend \in {"File", "Dax"}
Ids == 1..Records
Bytes == 1..Length
Atoms == Ids \X Bytes
Body(i) == {<<i,b>> : b \in Bytes}
Prefix(i,n) == {<<i,b>> : b \in 1..n}
Max(S) == IF S = {} THEN 0 ELSE CHOOSE x \in S : \A y \in S : y <= x

VARIABLE s
vars == <<s>>
Init == s = [phase |-> "Idle", cur |-> 1, written |-> {}, flushed |-> {},
  disk |-> {}, checked |-> {}, rawTail |-> 0, diskTail |-> 0,
  tailIssued |-> FALSE, ready |-> {}, pending |-> {}, lp |-> {}, ack |-> {},
  installed |-> {}, source |-> Ids, slot |-> "Idle", fenced |-> {},
  copyCalls |-> 0, copyFences |-> 0, finishFences |-> 0,
  stepBytes |-> 0, stepWork |-> 0, crashed |-> FALSE,
  refreshed |-> FALSE, reuseAt |-> 0, staleWrite |-> FALSE,
  reason |-> "", admitted |-> TRUE,
  issuer |-> [a \in Atoms |-> 0], lastWriter |-> 0, finishThread |-> 0,
  range |-> {}]

Reserve == /\ s.phase = "Idle" /\ s.slot = "Idle"
           \* Empty-header-before-Active allocator protocol and existing-tail
           \* flush/fence are retained, abstracted as a successful reserve.
           /\ s' = [s EXCEPT !.phase = "Write", !.slot = "Live",
                     !.stepBytes = 0, !.stepWork = 1]

Write(n,t) ==
  LET done == Cardinality(s.written \cap Body(s.cur))
      range == Prefix(s.cur, done+n) \ Prefix(s.cur, done)
      new == s.written \cup range
      owners == [a \in Atoms |-> IF a \in range THEN t ELSE s.issuer[a]]
  IN /\ s.phase = "Write" /\ s.slot = "Live"
     /\ n \in 1..ByteBudget /\ done+n <= Length
     /\ s' = [s EXCEPT !.written = new, !.range = range,
          !.issuer = owners, !.lastWriter = t, !.phase = "Flush",
          !.stepBytes = n, !.stepWork = 1]

\* Separate the completed write from a successful MS_SYNC/CLWB call: failure
\* or crash between them cannot advance the acknowledged native cursor.
\* Flush and its optional local fence belong to the SAME native increment.
Flush ==
  LET issued == s.flushed \cup (IF Fault = "SkipFlush" THEN {} ELSE s.range)
      drained == IF Backend = "File" THEN
                   (IF Fault = "SkipFlush" THEN {} ELSE s.range)
                 ELSE IF PerIncrementFence THEN
                   {a \in issued : s.issuer[a] = s.lastWriter}
                 ELSE {}
  IN /\ s.phase = "Flush"
     /\ s' = [s EXCEPT !.flushed = issued, !.disk = @ \cup drained,
          !.copyCalls = @+1,
          !.copyFences = @ + (IF PerIncrementFence THEN 1 ELSE 0),
          !.phase = IF Body(s.cur) \subseteq s.written THEN "Readback" ELSE "Write",
          !.stepBytes = 0, !.stepWork = 0]

Readback(n) ==
  LET done == Cardinality(s.checked \cap Body(s.cur))
      range == Prefix(s.cur, done+n) \ Prefix(s.cur, done)
  IN /\ s.phase = "Readback" /\ n \in 1..ByteBudget
     /\ done+n <= Length /\ range \subseteq s.written
     /\ s' = [s EXCEPT !.checked = @ \cup range,
          !.phase = IF done+n = Length THEN "Tail" ELSE "Readback",
          !.stepBytes = n, !.stepWork = 1]

SkipReadback == /\ Fault = "SkipReadback" /\ s.phase = "Readback"
                /\ s' = [s EXCEPT !.phase = "Tail", !.stepBytes = 0,
                          !.stepWork = 1]

Tail(t) == /\ s.phase = "Tail" /\ s.slot = "Live"
        /\ s' = [s EXCEPT !.rawTail = s.cur, !.tailIssued = TRUE,
                  !.diskTail = IF Backend = "File" THEN s.cur ELSE @,
                  !.finishThread = t,
                  !.phase = "Fence", !.stepBytes = 0, !.stepWork = 1]

\* Linux File MS_SYNC already completed each body and tail write. sync_data
\* remains before releasing the slot and is file-wide across host threads.
\* DAX SFENCE only drains CLWB issued by this thread/CPU: never borrow the
\* file contract for DAX. t independently varies across host calls.
FinishFence == /\ s.phase = "Fence"
  /\ s' = [s EXCEPT
       !.disk = IF Fault = "SkipFinishFence" THEN @ ELSE @ \cup
                  (IF Backend = "File" THEN s.written
                   ELSE {a \in s.flushed : s.issuer[a] = s.finishThread}),
       !.diskTail = IF Fault = "SkipFinishFence" THEN @ ELSE s.rawTail,
       !.fenced = IF Fault = "SkipFinishFence" THEN @ ELSE @ \cup {s.cur},
       !.finishFences = @ + (IF Fault = "SkipFinishFence" THEN 0 ELSE 1),
       !.phase = "Return", !.stepBytes = 0, !.stepWork = 1]

FinishReturn == /\ s.phase = "Return"
  /\ s' = [s EXCEPT !.ready = @ \cup {s.cur}, !.slot = "Idle",
            !.phase = "Stage", !.stepBytes = 0, !.stepWork = 1]

Stage == /\ s.phase = "Stage" /\ s.cur \in s.ready
  /\ s' = [s EXCEPT !.pending = @ \cup {s.cur},
       !.cur = IF Cardinality(s.pending)+1 < GroupLimit /\ s.cur < Records
               THEN @+1 ELSE @,
       !.phase = IF Cardinality(s.pending)+1 < GroupLimit /\ s.cur < Records
                 THEN "Idle" ELSE "Publish",
       !.stepBytes = 0, !.stepWork = 1]

\* Wrapper append can fail before LP. LP is the existing atomic recovery
\* decision for a bounded group; it is not inferred from a visible raw tail.
Publish == /\ s.phase = "Publish" /\ s.pending # {}
           /\ s' = [s EXCEPT !.phase = "LP", !.stepBytes = 0, !.stepWork = 1]
LP == /\ s.phase = "LP"
      /\ s' = [s EXCEPT !.lp = @ \cup s.pending, !.phase = "Ack",
                !.stepBytes = 0, !.stepWork = 1]
Ack == /\ s.phase = "Ack"
       /\ s' = [s EXCEPT !.ack = @ \cup s.pending, !.phase = "Install",
                 !.stepBytes = 0, !.stepWork = 1]
Install(i) == /\ s.phase = "Install" /\ i \in s.pending \ s.installed
              /\ s' = [s EXCEPT !.installed = @ \cup {i},
                        !.stepBytes = 0, !.stepWork = 1]
Installed == /\ s.phase = "Install" /\ s.pending \subseteq s.installed
             /\ s' = [s EXCEPT !.phase = "Retire", !.stepBytes = 0,
                       !.stepWork = 1]
\* Completed liveness, dependencies, and MVCC/alias admission remain existing
\* caller obligations; this model does not manufacture retirement authority.
Retire == /\ s.phase = "Retire" /\ s.admitted
          /\ s.pending \subseteq s.lp \cap s.installed
          /\ s' = [s EXCEPT !.source = @ \ s.pending, !.pending = {},
               !.phase = IF s.cur < Records THEN "Idle" ELSE "Done",
               !.cur = IF s.cur < Records THEN @+1 ELSE @,
               !.stepBytes = 0, !.stepWork = 1]

\* Explicit failure AFTER any successful native primitive also covers a lost
\* acknowledgement. Before-primitive failure is its preceding state's Fail.
LivePhases == {"Write","Flush","Readback","Tail","Fence","Return","Stage",
               "Publish","LP","Ack","Install","Retire"}
Fail == /\ s.phase \in LivePhases
        /\ s' = [s EXCEPT !.phase = "NeedsRefresh", !.slot = "Abandoned",
                  !.reason = "io-or-drop", !.stepBytes = 0, !.stepWork = 0]

\* Crash can preserve ANY subset of unfenced written atoms. Even a flush not
\* followed by a fence can reach storage, and the tail can outrun the body.
\* Header validity/torn-write rejection is delegated to existing native repair;
\* t enumerates all valid prefix tails, including the dangerous advanced one.
Crash(d,t) == /\ s.phase \in LivePhases \cup {"Idle","Done","NeedsRefresh"}
             /\ ~s.crashed /\ d \subseteq s.written \ s.disk
             /\ t \in s.diskTail..s.rawTail
             /\ s' = [s EXCEPT !.disk = @ \cup d, !.diskTail = t,
                    !.phase = "Reopen", !.slot = "Abandoned",
                    !.crashed = TRUE, !.reason = "crash",
                    !.stepBytes = 0, !.stepWork = 0]

\* Refresh discards pending/proofs and replays exact committed LPs, including
\* lost acknowledgements/partial resident installs. No uncommitted source dies.
Refresh == /\ s.phase \in {"NeedsRefresh","Reopen"}
  /\ s' = [s EXCEPT !.phase = "Clean", !.slot = "Idle", !.refreshed = TRUE,
       !.rawTail = IF s.crashed THEN s.diskTail ELSE @,
       !.ready = {}, !.pending = {}, !.ack = s.lp, !.installed = s.lp,
       !.stepBytes = 0, !.stepWork = 1]

\* A fresh token can reuse uncommitted space only after refresh, at the
\* observed tail. Its nonce is distinct even if chunk/generation stay equal.
Reuse == /\ s.phase = "Clean"
         /\ s' = [s EXCEPT !.phase = "Reused", !.reuseAt = s.rawTail+1,
                   !.stepBytes = 0, !.stepWork = 1]
BadReuse == /\ Fault = "EarlyReuse" /\ s.phase = "NeedsRefresh"
            /\ s' = [s EXCEPT !.phase = "Reused", !.reuseAt = s.cur,
                      !.stepBytes = 0, !.stepWork = 1]
StaleWrite == /\ Fault = "StaleToken" /\ s.phase = "Reused"
              /\ s' = [s EXCEPT !.staleWrite = TRUE, !.phase = "Stale",
                        !.stepBytes = 1, !.stepWork = 1]
EarlyRetire == /\ Fault = "EarlyRetire" /\ s.phase = "Publish"
               /\ s' = [s EXCEPT !.source = @ \ s.pending,
                         !.stepBytes = 0, !.stepWork = 1]

Next == Reserve \/ (\E n \in 1..ByteBudget : Readback(n))
        \/ (\E n \in 1..ByteBudget, t \in {1,2} : Write(n,t))
        \/ (\E t \in {1,2} : Tail(t))
        \/ Flush \/ SkipReadback \/ FinishFence \/ FinishReturn \/ Stage
        \/ Publish \/ LP \/ Ack \/ (\E i \in Ids : Install(i))
        \/ Installed \/ Retire \/ Fail
        \/ (\E d \in SUBSET (s.written \ s.disk), t \in s.diskTail..s.rawTail : Crash(d,t))
        \/ Refresh \/ Reuse \/ BadReuse \/ StaleWrite \/ EarlyRetire
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.written \subseteq Atoms /\ s.flushed \subseteq s.written
          /\ s.disk \subseteq s.written /\ s.checked \subseteq s.written
          /\ s.diskTail \in 0..Records /\ s.rawTail \in 0..Records
          /\ s.lp \subseteq Ids /\ s.source \subseteq Ids
          /\ s.pending \subseteq Ids /\ s.installed \subseteq s.lp
Budget == /\ s.stepBytes <= ByteBudget /\ s.stepWork <= 1
          /\ Cardinality(s.pending) <= GroupLimit
ReadyDurable == \A i \in s.ready : Body(i) \subseteq s.disk /\ i <= s.diskTail
TailBodyOrdered == \A i \in 1..s.diskTail : Body(i) \subseteq s.disk
FinishAckRequiresFence == s.ready \subseteq s.fenced
CommitRequiresFence == s.lp \subseteq s.fenced
ReadbackRequired == \A i \in s.ready : Body(i) \subseteq s.checked
CommitDurable == \A i \in s.lp : Body(i) \subseteq s.disk /\ i <= s.diskTail
SourcePreserved == Ids \ s.lp \subseteq s.source
RecoveryReadable == \A i \in Ids : IF i \in s.lp THEN Body(i) \subseteq s.disk
                                  ELSE i \in s.source
ReuseSafe == s.reuseAt > 0 => s.refreshed /\ s.reuseAt > Max(s.lp)
NoStaleWrite == ~s.staleWrite

\* Negated existential witnesses: TLC MUST violate the selected invariant.
WitnessSavings == ~(s.phase = "Done" /\ s.lp = Ids /\ s.source = {}
                    /\ s.copyFences = 0 /\ s.copyCalls >= Records
                    /\ s.finishFences = Records)
WitnessScratchTail == ~(s.phase = "Clean" /\ s.crashed /\ s.diskTail > 0
                        /\ s.lp = {} /\ ~Body(s.diskTail) \subseteq s.disk
                        /\ s.source = Ids)
WitnessLostAck == ~(s.phase = "Reopen" /\ s.lp # {} /\ s.ack # s.lp)
WitnessReplay == ~(s.phase = "Clean" /\ s.crashed /\ s.lp # {}
                   /\ s.installed = s.lp)
WitnessReuse == ~(s.phase = "Reused" /\ s.refreshed /\ s.reuseAt = 1)
WitnessPartialInstall == ~(s.phase = "Reopen" /\ Cardinality(s.lp) = 2
                           /\ Cardinality(s.installed) = 1)
WitnessThreadHandoff == ~(s.phase = "Done" /\ s.lastWriter # s.finishThread
                          /\ s.copyFences = 0 /\ s.lp = Ids)
WitnessPendingCrash == ~(s.phase = "Reopen" /\ s.pending # {}
                         /\ s.lp = {} /\ s.source = Ids)
WitnessBodyBeforeFence == ~(s.phase = "Fence" /\ s.cur = 1
                            /\ Body(1) \subseteq s.disk
                            /\ s.diskTail = 1 /\ s.finishFences = 0
                            /\ s.copyFences = 0)
=============================================================================
