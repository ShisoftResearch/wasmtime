-------------------------- MODULE SmallCopyBatch --------------------------
EXTENDS Naturals, FiniteSets, TLC

\* One exact existing RawCopyReservation for a concatenation of small records.
\* No virtual tail, no second raw slot, no per-record reservation or finish.
CONSTANTS Len1, Len2, Scope2, Window, SmallLimit, MaxRecords, ByteBudget,
          Backend, Fault
ASSUME /\ Len1 \in 1..3 /\ Len2 \in 1..3 /\ Scope2 \in {1,2}
       /\ Window \in 1..6 /\ SmallLimit \in 1..3
       /\ MaxRecords \in 1..2 /\ ByteBudget \in 1..6
       /\ Backend \in {"File", "Dax"}
Ids == {1,2}
Len(i) == IF i = 1 THEN Len1 ELSE Len2
Scope(i) == IF i = 1 THEN 1 ELSE Scope2
End(i) == IF i = 1 THEN Len1 ELSE Len1+Len2
Part(i) == (End(i)-Len(i)+1)..End(i)
VARIABLE s
vars == <<s>>
Space == 1..(Len1+Len2)
Planned == 1..s.count
Prefix(i,n) == (End(i)-Len(i)+1)..(End(i)-Len(i)+n)
Init == s = [phase |-> "Validate", next |-> 1, count |-> 0, total |-> 0,
  srcChecked |-> [i \in Ids |-> 0], buffer |-> {}, written |-> {},
  checked |-> {}, ranges |-> [i \in Ids |-> {}], disk |-> {},
  rawTail |-> 0, diskTail |-> 0, slot |-> "Idle", finished |-> FALSE,
  consumed |-> FALSE, closed |-> {}, pending |-> {}, lp |-> {}, ack |-> {},
  installed |-> {}, source |-> Ids, budget |-> ByteBudget,
  stepBytes |-> 0, stepWork |-> 0, shrunk |-> FALSE,
  writeCalls |-> 0, bodyFlushes |-> 0, finishCalls |-> 0,
  writer |-> 0, finisher |-> 0, range |-> {},
  issuer |-> [a \in Space |-> 0], crashed |-> FALSE,
  refreshed |-> FALSE, reuseAt |-> 0, legacyBlocked |-> FALSE,
  overlap |-> FALSE, staleWrite |-> FALSE, reason |-> "",
  deferred |-> FALSE]

\* Source CRC/extent validation remains ranged and precedes buffering/admission.
Validate(n) == /\ s.phase = "Validate" /\ n \in 1..s.budget
  /\ s.srcChecked[s.next]+n <= Len(s.next)
  /\ s' = [s EXCEPT !.srcChecked[s.next] = @+n,
       !.phase = IF s.srcChecked[s.next]+n = Len(s.next) THEN "Consider" ELSE @,
       !.stepBytes = n, !.stepWork = 1]

Fits == /\ Len(s.next) <= SmallLimit
        /\ (s.count < MaxRecords \/ Fault = "CountOverflow")
        /\ (s.total+Len(s.next) <= Window \/ Fault = "Overflow")
        /\ (s.count = 0 \/ Scope(s.next) = 1 \/ Fault = "WrongScope")
Admit == /\ s.phase = "Consider" /\ Fits
         /\ s' = [s EXCEPT !.count = @+1, !.total = @+Len(s.next),
                   !.phase = "Buffer", !.stepBytes = 0, !.stepWork = 1]
Boundary == /\ s.phase = "Consider" /\ ~Fits
            /\ s' = [s EXCEPT !.phase = IF s.count = 0 THEN "Fallback" ELSE "Reserve",
                 !.deferred = TRUE,
                 !.reason = IF Len(s.next) > SmallLimit THEN "large"
                      ELSE IF Scope(s.next) # 1 THEN "scope" ELSE "capacity",
                 !.stepBytes = 0, !.stepWork = 1]

Buffer(n) ==
  LET done == Cardinality(s.buffer \cap Part(s.next))
      range == Prefix(s.next,done+n) \ Prefix(s.next,done)
  IN /\ s.phase = "Buffer" /\ n \in 1..s.budget /\ done+n <= Len(s.next)
     /\ s' = [s EXCEPT !.buffer = @ \cup range,
          !.phase = IF done+n = Len(s.next) THEN "NextRecord" ELSE @,
          !.stepBytes = n, !.stepWork = 1]
NextRecord == /\ s.phase = "NextRecord"
  /\ s' = [s EXCEPT !.next = IF s.next < 2 THEN @+1 ELSE @,
       !.phase = IF s.next < 2 THEN "Validate" ELSE "Reserve",
       !.stepBytes = 0, !.stepWork = 1]

\* Existing native reserve: exact aggregate length, one original physical tail,
\* one region/incarnation/generation, and the SAME raw slot as legacy copying.
Reserve == /\ s.phase = "Reserve" /\ s.slot = "Idle" /\ s.total > 0
  /\ s.buffer = 1..s.total
  /\ s' = [s EXCEPT !.slot = "Live", !.phase = "Write",
       !.ranges = [i \in Ids |-> IF i > s.count THEN {}
                    ELSE IF Fault = "OverlapPartition" /\ i = 2 THEN Part(1)
                    ELSE Part(i)], !.stepBytes = 0, !.stepWork = 1]

\* A single call can write the aggregate if it fits the CURRENT host budget.
\* Shrinking the budget instead uses existing bounded raw increments, without
\* weakening the fixed batch bound or inventing a second reservation.
Write(n,t) ==
  LET done == Cardinality(s.written)
      range == (done+1)..(done+n)
  IN /\ s.phase = "Write" /\ s.slot = "Live" /\ ~s.consumed
     /\ n \in 1..s.budget /\ done+n <= s.total /\ range \subseteq s.buffer
     /\ s' = [s EXCEPT !.written = @ \cup range, !.range = range,
          !.issuer = [a \in Space |-> IF a \in range THEN t ELSE s.issuer[a]],
          !.writer = t, !.phase = "Flush", !.stepBytes = n, !.stepWork = 1]

\* Existing per-increment MS_SYNC (File), or CLWB + local SFENCE (DAX).
\* Flush/fence stays on the issuing thread in the SAME native method call.
Flush == /\ s.phase = "Flush"
  /\ s' = [s EXCEPT
       !.disk = IF Fault = "DropBodyPersist" \/
                   (Backend = "Dax" /\ Fault = "DaxCrossThread")
                THEN @ ELSE @ \cup s.range,
       !.writeCalls = @+1, !.bodyFlushes = @+1,
       !.phase = IF s.written = 1..s.total THEN "Verify" ELSE "Write",
       !.stepBytes = 0, !.stepWork = 0]

Verify(i,n) ==
  LET done == Cardinality(s.checked \cap Part(i))
      range == Prefix(i,done+n) \ Prefix(i,done)
  IN /\ s.phase = "Verify" /\ i \in Planned /\ n \in 1..s.budget
     /\ done+n <= Len(i) /\ range \subseteq s.written
     /\ s.ranges[i] = Part(i)
     /\ s' = [s EXCEPT !.checked = @ \cup range,
                       !.stepBytes = n, !.stepWork = 1]
Verified == /\ s.phase = "Verify"
            /\ (s.checked = 1..s.total \/ Fault = "SkipReadback")
            /\ s' = [s EXCEPT !.phase = "Finish", !.stepBytes = 0, !.stepWork = 1]

\* Existing finish consumes the one aggregate token. Tail is updated ONCE,
\* after all per-record checks. Its flush and fence remain one native call;
\* separate transitions expose errors/crashes inside that call.
Tail(t) == /\ s.phase = "Finish" /\ s.written = 1..s.total
          /\ s.slot = "Live" /\ ~s.consumed
          /\ s' = [s EXCEPT !.consumed = TRUE, !.rawTail = s.total,
               !.finisher = t, !.phase = "TailFlush",
               !.stepBytes = 0, !.stepWork = 1]
TailFlush == /\ s.phase = "TailFlush"
             /\ s' = [s EXCEPT !.diskTail = IF Backend = "File" THEN s.rawTail ELSE @,
                       !.phase = "TailFence", !.stepBytes = 0, !.stepWork = 0]
TailFence == /\ s.phase = "TailFence"
  /\ s' = [s EXCEPT !.disk = @ \cup
         (IF Backend = "File" THEN s.written
          ELSE {a \in s.written : s.issuer[a] = s.finisher}),
       !.diskTail = s.rawTail, !.phase = "FinishReturn",
       !.stepBytes = 0, !.stepWork = 0]
FinishReturn == /\ s.phase = "FinishReturn"
  /\ s' = [s EXCEPT !.slot = "Idle", !.finished = TRUE,
       !.finishCalls = @+1, !.phase = "Promote", !.stepBytes = 0, !.stepWork = 0]

\* Change unpublished=false one proof at a time only after aggregate finish.
Promote(i) == /\ s.phase = "Promote" /\ s.finished /\ i \in Planned \ s.closed
             /\ s' = [s EXCEPT !.closed = @ \cup {i}, !.stepBytes = 0, !.stepWork = 1]
Stage(i) == /\ s.phase = "Promote" /\ i \in s.closed \ s.pending
           /\ s' = [s EXCEPT !.pending = @ \cup {i}, !.stepBytes = 0, !.stepWork = 1]
Publish == /\ s.phase = "Promote" /\ s.pending = Planned
           /\ s' = [s EXCEPT !.phase = "LP", !.stepBytes = 0, !.stepWork = 1]
LP == /\ s.phase = "LP"
      /\ s' = [s EXCEPT !.lp = s.pending, !.phase = "Ack", !.stepBytes = 0, !.stepWork = 1]
Ack == /\ s.phase = "Ack"
       /\ s' = [s EXCEPT !.ack = s.lp, !.phase = "Install", !.stepBytes = 0, !.stepWork = 1]
Install(i) == /\ s.phase = "Install" /\ i \in s.lp \ s.installed
              /\ s' = [s EXCEPT !.installed = @ \cup {i}, !.stepBytes = 0, !.stepWork = 1]
Retire == /\ s.phase = "Install" /\ s.installed = s.lp
          /\ s' = [s EXCEPT !.source = @ \ s.lp, !.phase = "Done",
                    !.stepBytes = 0, !.stepWork = 1]

Active == {"Write","Flush","Verify","Finish","TailFlush","TailFence",
           "FinishReturn","Promote","LP","Ack","Install"}
Fail == /\ s.phase \in Active
        /\ s' = [s EXCEPT !.phase = "NeedsRefresh", !.slot = "Abandoned",
                  !.stepBytes = 0, !.stepWork = 0]
Crash(d,t) == /\ s.phase \in Active \cup {"Done","NeedsRefresh"}
             /\ ~s.crashed /\ d \subseteq s.written \ s.disk
             /\ t \in {s.diskTail,s.rawTail}
             /\ s' = [s EXCEPT !.phase = "Reopen", !.slot = "Abandoned",
                  !.disk = @ \cup d, !.diskTail = t, !.crashed = TRUE,
                  !.stepBytes = 0, !.stepWork = 0]
Refresh == /\ s.phase \in {"NeedsRefresh","Reopen"}
  /\ s' = [s EXCEPT !.phase = "Clean", !.slot = "Idle", !.refreshed = TRUE,
       !.rawTail = IF s.crashed THEN s.diskTail ELSE @,
       !.closed = {}, !.pending = {}, !.ack = s.lp, !.installed = s.lp,
       !.stepBytes = 0, !.stepWork = 1]
Reuse == /\ s.phase = "Clean"
         /\ s' = [s EXCEPT !.phase = "Reused", !.reuseAt = s.rawTail+1,
                   !.stepBytes = 0, !.stepWork = 1]

\* The pre-existing raw slot rejects legacy/mixed/raw calls while the aggregate
\* reservation is live. A separate uncoordinated batch slot is a faulty design.
LegacyAttempt == /\ s.slot = "Live" /\ ~s.legacyBlocked
  /\ s' = [s EXCEPT !.legacyBlocked = TRUE,
       !.overlap = Fault = "SeparateRawSlot", !.stepBytes = 0, !.stepWork = 0]
BadReuse == /\ Fault = "EarlyReuse" /\ s.phase = "NeedsRefresh"
            /\ s' = [s EXCEPT !.phase = "Reused", !.reuseAt = 1,
                      !.stepBytes = 0, !.stepWork = 1]
StaleWrite == /\ Fault = "StaleToken" /\ s.phase = "Reused"
              /\ s' = [s EXCEPT !.staleWrite = TRUE, !.phase = "Stale",
                        !.stepBytes = 1, !.stepWork = 1]
EarlyProof == /\ Fault = "EarlyProof" /\ s.phase = "Finish"
              /\ s' = [s EXCEPT !.closed = Planned, !.stepBytes = 0, !.stepWork = 1]
EarlyLP == /\ Fault = "EarlyLP" /\ s.phase = "Finish"
           /\ s' = [s EXCEPT !.lp = Planned, !.stepBytes = 0, !.stepWork = 1]
EarlyRetire == /\ Fault = "EarlyRetire" /\ s.phase = "LP"
               /\ s' = [s EXCEPT !.source = @ \ Planned, !.stepBytes = 0, !.stepWork = 1]

\* A caller may change slice_bytes between host calls. Never split a paired
\* native write/flush or finish/flush/fence with this transition.
SetBudget(b) == /\ s.phase \in {"Validate","Consider","Buffer","NextRecord",
                                "Reserve","Write","Verify","Finish","Promote"}
               /\ b \in 1..ByteBudget /\ b # s.budget
               /\ s' = [s EXCEPT !.budget = b, !.shrunk = @ \/ b < s.budget,
                         !.stepBytes = 0, !.stepWork = 0]
Next == (\E n \in 1..s.budget : Validate(n) \/ Buffer(n))
        \/ Admit \/ Boundary \/ NextRecord \/ Reserve
        \/ (\E n \in 1..s.budget, t \in {1,2} : Write(n,t)) \/ Flush
        \/ (\E i \in Ids, n \in 1..s.budget : Verify(i,n)) \/ Verified
        \/ (\E t \in {1,2} : Tail(t)) \/ TailFlush \/ TailFence \/ FinishReturn
        \/ (\E i \in Ids : Promote(i) \/ Stage(i) \/ Install(i))
        \/ Publish \/ LP \/ Ack \/ Retire \/ Fail
        \/ (\E d \in SUBSET (s.written \ s.disk), t \in {s.diskTail,s.rawTail} : Crash(d,t))
        \/ Refresh \/ Reuse \/ LegacyAttempt \/ BadReuse \/ StaleWrite
        \/ EarlyProof \/ EarlyLP \/ EarlyRetire
        \/ (\E b \in 1..ByteBudget : SetBudget(b))
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.buffer \subseteq Space /\ s.written \subseteq s.buffer
          /\ s.disk \subseteq s.written /\ s.checked \subseteq s.written
          /\ s.closed \subseteq Planned /\ s.pending \subseteq s.closed
          /\ s.lp \subseteq Planned /\ s.installed \subseteq s.lp
Bounds == /\ s.count <= MaxRecords /\ s.total <= Window
          /\ Cardinality(s.buffer) <= Window /\ Cardinality(s.pending) <= MaxRecords
Budget == /\ s.stepBytes <= s.budget /\ s.stepWork <= 1
SingleScope == \A i \in Planned : Scope(i) = 1
PartitionExact == s.written # {} \/ s.slot # "Idle" =>
                    \A i \in Planned : s.ranges[i] = Part(i)
TailComplete == s.diskTail > 0 => (1..s.diskTail) \subseteq s.disk
OneTail == s.rawTail \in {0,s.total} /\ s.diskTail \in {0,s.total}
ClosedDurable == s.closed # {} => s.finished /\ s.diskTail = s.total
                                     /\ (1..s.total) \subseteq s.disk
ClosedVerified == \A i \in s.closed : Part(i) \subseteq s.checked
                                         /\ s.srcChecked[i] = Len(i)
CommitClosed == s.lp # {} => s.finished /\ s.diskTail = s.total
CommitDurable == \A i \in s.lp : Part(i) \subseteq s.disk
SourcePreserved == Ids \ s.lp \subseteq s.source
ReuseSafe == s.reuseAt > 0 => s.refreshed /\ (s.lp # {} => s.reuseAt > s.total)
NoOverlap == ~s.overlap
NoStaleWrite == ~s.staleWrite

WitnessAmortized == ~(s.phase = "Done" /\ s.count = 2 /\ s.lp = Ids
                     /\ s.bodyFlushes = 1 /\ s.finishCalls = 1)
WitnessShrunkBudget == ~(s.phase = "Done" /\ s.count = 2 /\ s.shrunk
                         /\ s.writeCalls > 1 /\ s.finishCalls = 1)
WitnessThreadHandoff == ~(s.phase = "Done" /\ s.writer # s.finisher /\ s.count = 2)
WitnessPartialCrash == ~(s.phase = "Reopen" /\ s.disk # {} /\ s.disk # 1..s.total
                         /\ s.diskTail = 0 /\ s.lp = {} /\ s.source = Ids)
WitnessFinishedUncommitted == ~(s.phase = "Reopen" /\ s.finished /\ s.lp = {}
                                /\ s.diskTail = s.total /\ s.source = Ids)
WitnessLostAck == ~(s.phase = "Reopen" /\ s.lp # {} /\ s.ack # s.lp)
WitnessReplay == ~(s.phase = "Clean" /\ s.crashed /\ s.lp # {} /\ s.installed = s.lp)
WitnessPartialInstall == ~(s.phase = "Reopen" /\ s.lp = Ids /\ Cardinality(s.installed) = 1)
WitnessReuse == ~(s.phase = "Reused" /\ s.refreshed /\ s.reuseAt = 1)
WitnessLegacyBlocked == ~(s.slot = "Live" /\ s.legacyBlocked /\ ~s.overlap)
WitnessBoundary == ~(s.phase = "Done" /\ s.deferred /\ s.count = 1
                     /\ s.lp = {1} /\ 2 \in s.source)
=============================================================================
