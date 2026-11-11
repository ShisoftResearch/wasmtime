--------------------------- MODULE LargeCopyWindow ---------------------------
EXTENDS Integers, FiniteSets, TLC
CONSTANTS Window, Increment, Length, Attempts, Mode, Mutation
VARIABLE s
vars == <<s>>
Bytes == 1..Length
Zero == [i \in Bytes |-> 0]
Optimized == (Mode = "Linux" /\ Length > Window) \/ Mutation = "all-paths"
NeedsIncrementFence == Mode \in {"Dax", "OtherFile"}
Complete(d) == \A i \in Bytes : d[i] = s.epoch
Persist(d, from, count) ==
  [i \in Bytes |-> IF i \in (from + 1)..(from + count) THEN s.mem[i] ELSE d[i]]
Init == s = [epoch |-> 1, phase |-> "write", written |-> 0, filled |-> 0,
  synced |-> 0, mem |-> Zero, disk |-> Zero, tail |-> 0, tailD |-> 0,
  checked |-> FALSE, rawDone |-> FALSE, cert |-> FALSE, certAck |-> FALSE,
  installed |-> FALSE, retired |-> FALSE, live |-> TRUE, refreshed |-> TRUE,
  lastWrite |-> 0, lastSync |-> 0, syncStart |-> 0, syncLen |-> 0,
  syncKind |-> "none", windowSeen |-> FALSE, suffixSeen |-> FALSE,
  lostAt |-> "none", dirtyCrash |-> FALSE, dirtyReuse |-> FALSE,
  staleWrite |-> FALSE, incrementalFence |-> TRUE]

Write(n) ==
  /\ s.phase = "write" /\ s.live /\ s.written < Length
  /\ n \in 1..Increment /\ s.written + n <= Length
  /\ LET end == s.written + n
         pending == end - s.synced
         needs == ~Optimized \/ IF Mutation = "strict-crossing"
                  THEN pending > Window ELSE pending >= Window
         amount == IF Optimized THEN
                     (IF Mutation = "flush-backlog" THEN pending ELSE Window)
                   ELSE n
     IN s' = [s EXCEPT
       !.mem = [i \in Bytes |-> IF i \in (s.written + 1)..end THEN s.epoch ELSE s.mem[i]],
       !.filled = end, !.lastWrite = n,
       !.syncStart = IF Mutation = "skip-earlier" THEN s.written ELSE s.synced,
       !.syncLen = IF needs THEN amount ELSE 0,
       !.syncKind = IF Optimized THEN "window" ELSE "increment",
       !.phase = IF needs THEN "sync" ELSE "ack",
       !.incrementalFence = ~NeedsIncrementFence]
SyncOK ==
  /\ s.phase = "sync"
  /\ s' = [s EXCEPT
       !.disk = Persist(s.disk, s.syncStart, s.syncLen),
       !.synced = IF Mutation = "advance-filled" THEN s.filled ELSE s.synced + s.syncLen,
       !.lastSync = s.syncLen,
       !.windowSeen = s.windowSeen \/ s.syncKind = "window",
       !.suffixSeen = s.suffixSeen \/ s.syncKind = "suffix",
       !.phase = IF s.syncKind = "suffix" THEN "tail"
                 ELSE IF NeedsIncrementFence THEN "increment-fence" ELSE "ack"]
IncrementFence ==
  /\ s.phase = "increment-fence"
  /\ s' = [s EXCEPT !.incrementalFence = TRUE, !.phase = "ack"]
Ack ==
  /\ s.phase = "ack"
  /\ s' = [s EXCEPT !.written = s.filled, !.phase = "write"]
Readback ==
  /\ s.phase = "write" /\ s.written = Length
  /\ Complete(s.mem)
  /\ s' = [s EXCEPT !.checked = Mutation # "skip-readback", !.phase = "finish"]
BeginFinish ==
  /\ s.phase = "finish"
  /\ s' = [s EXCEPT
       !.syncStart = s.synced, !.syncLen = Length - s.synced,
       !.syncKind = "suffix",
       !.phase = IF Length > s.synced /\ Mutation # "skip-suffix"
                 THEN "sync" ELSE "tail"]
TailWrite ==
  /\ s.phase = "tail"
  /\ s' = [s EXCEPT !.tail = Length, !.phase = "tail-sync"]
TailSync ==
  /\ s.phase = "tail-sync"
  /\ s' = [s EXCEPT !.tailD = s.tail, !.phase = "tail-fence"]
TailFence ==
  /\ s.phase = "tail-fence"
  /\ s' = [s EXCEPT !.rawDone = TRUE, !.live = FALSE, !.phase = "finished"]
Certificate ==
  /\ s.phase = "finished"
  /\ s' = [s EXCEPT !.cert = TRUE, !.certAck = TRUE, !.phase = "install"]
Install ==
  /\ s.phase = "install" /\ s.certAck
  /\ s' = [s EXCEPT !.installed = TRUE, !.phase = "done"]
Retire ==
  /\ ~s.retired
  /\ (s.installed \/ (Mutation = "early-retire" /\ s.rawDone))
  /\ s' = [s EXCEPT !.retired = TRUE]

\* Successful sync is a durable range guarantee. Before/after failures may
\* leave none, some, or all of the range persisted; acknowledgement is distinct.
Fail ==
  /\ s.phase \in {"write", "sync", "increment-fence", "ack", "finish",
                  "tail", "tail-sync", "tail-fence"}
  /\ s' = [s EXCEPT !.phase = "poison", !.refreshed = FALSE]
LostSync ==
  /\ s.phase = "sync"
  /\ s' = [s EXCEPT !.disk = Persist(s.disk, s.syncStart, s.syncLen),
       !.lastSync = s.syncLen, !.lostAt = s.syncKind,
       !.phase = "poison", !.refreshed = FALSE]
LostTailSync ==
  /\ s.phase = "tail-sync"
  /\ s' = [s EXCEPT !.tailD = s.tail, !.lostAt = "tail-sync",
                    !.phase = "poison", !.refreshed = FALSE]
LostTailFence ==
  /\ s.phase = "tail-fence"
  /\ s' = [s EXCEPT !.lostAt = "tail-fence",
       !.rawDone = Mutation = "ignore-finish-error",
       !.live = Mutation # "ignore-finish-error",
       !.phase = IF Mutation = "ignore-finish-error" THEN "finished" ELSE "poison",
       !.refreshed = FALSE]
CertFailure(committed) ==
  /\ s.phase = "finished" /\ committed \in BOOLEAN
  /\ s' = [s EXCEPT !.cert = committed, !.certAck = FALSE,
       !.lostAt = IF committed THEN "certificate" ELSE "certificate-before",
       !.phase = "recovery", !.refreshed = FALSE]
Drop ==
  /\ s.live /\ s.phase # "recovery"
  /\ s' = [s EXCEPT !.live = FALSE, !.phase = "abandoned", !.refreshed = FALSE]
\* Dirty mmap writes can persist in ANY order, even before an explicit sync or
\* after an error. Tail persistence is also independent once the header is dirty.
Background(i) ==
  /\ i \in Bytes /\ s.disk[i] # s.mem[i]
  /\ s' = [s EXCEPT !.disk[i] = s.mem[i]]
BackgroundTail ==
  /\ s.tailD # s.tail
  /\ s' = [s EXCEPT !.tailD = s.tail]
Crash ==
  /\ s.phase \notin {"recovery", "reusable"}
  /\ s' = [s EXCEPT !.mem = s.disk, !.tail = s.tailD, !.live = FALSE,
       !.phase = "recovery", !.refreshed = FALSE,
       !.dirtyCrash = s.dirtyCrash \/ (s.filled > s.synced /\ ~Complete(s.disk))]
Recover ==
  /\ s.phase = "recovery"
  /\ s' = IF s.cert THEN [s EXCEPT !.certAck = TRUE, !.phase = "install"]
          ELSE [s EXCEPT !.phase = "abandoned", !.live = FALSE]
Refresh ==
  /\ s.phase = "abandoned" /\ ~s.live
  \* Failed refresh is stuttering. Only success releases the reservation slot.
  /\ s' = [s EXCEPT !.phase = "reusable", !.refreshed = TRUE]
Reuse ==
  /\ s.epoch < Attempts
  /\ s.phase = "reusable" \/ (Mutation = "reuse-before-refresh" /\ s.phase = "abandoned")
  /\ ~s.cert /\ ~s.live
  \* Visible tail 0: same unclosed range may be overwritten, retaining
  \* dirty/stable scratch. Visible tail Length: select a fresh extent, never overwrite
  \* the closed orphan. Prior source remains retained in either case.
  /\ s' = [s EXCEPT !.epoch = s.epoch + 1, !.phase = "write", !.live = TRUE,
       !.written = 0, !.filled = 0, !.synced = 0,
       !.mem = IF s.tail = 0 THEN s.mem ELSE Zero,
       !.disk = IF s.tail = 0 THEN s.disk ELSE Zero,
       !.dirtyReuse = s.dirtyReuse \/ (s.tail = 0 /\ \E i \in Bytes : s.mem[i] # 0),
       !.tail = 0, !.tailD = 0, !.checked = FALSE, !.rawDone = FALSE,
       !.cert = FALSE, !.certAck = FALSE, !.installed = FALSE,
       !.syncLen = 0, !.syncKind = "none", !.lostAt = "none",
       !.incrementalFence = TRUE]
StaleWrite ==
  /\ Mutation = "stale-token" /\ s.epoch > 1 /\ s.live
  /\ s' = [s EXCEPT !.mem[1] = s.epoch - 1, !.staleWrite = TRUE]
EarlyCertificate ==
  /\ Mutation = "tail-is-certificate" /\ s.tailD = Length /\ ~s.rawDone
  /\ s' = [s EXCEPT !.cert = TRUE]

Next == (\E n \in 1..Increment : Write(n)) \/ SyncOK \/ IncrementFence \/ Ack \/
  Readback \/ BeginFinish \/ TailWrite \/ TailSync \/ TailFence \/ Certificate \/
  Install \/ Retire \/ Fail \/ LostSync \/ LostTailSync \/ LostTailFence \/
  (\E c \in BOOLEAN : CertFailure(c)) \/ Drop \/
  (\E i \in Bytes : Background(i)) \/ BackgroundTail \/ Crash \/ Recover \/
  Refresh \/ Reuse \/ StaleWrite \/ EarlyCertificate \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars

Accounting == 0 <= s.synced /\ s.synced <= s.filled /\ s.filled <= Length /\
              0 <= s.written /\ s.written <= s.filled
SyncRange == s.phase = "sync" => s.syncLen > 0 /\ s.syncStart + s.syncLen <= s.filled
TransientBound == s.filled - s.synced < Window + Increment
WriteBound == s.lastWrite <= Increment
WorkBound == s.lastSync <= Window
ReturnedBound == (s.phase = "write" /\ s.live) =>
  IF Optimized THEN s.written - s.synced < Window ELSE s.written = s.synced
PrefixSound == \A i \in 1..s.synced : s.disk[i] = s.epoch
TailOrdered == s.tail = Length => s.synced = Length /\ s.checked
DurableTailSafe == s.tailD = Length => Complete(s.disk)
CertificateSafe == s.cert => s.rawDone /\ s.checked /\ s.tailD = Length /\ Complete(s.disk)
FinishAcknowledged == s.rawDone => s.lostAt # "tail-fence"
SourceRetained == s.retired => s.installed /\ s.cert /\ s.certAck /\ Complete(s.disk)
ReuseRequiresRefresh == (s.live /\ s.phase # "poison") => s.refreshed
NoStaleToken == ~s.staleWrite
UnchangedPaths == (Mode # "Linux" \/ Length <= Window) /\ s.phase = "write" =>
                  s.synced = s.written /\ s.incrementalFence
PoisonNoAuthority == s.phase \in {"poison", "abandoned", "reusable"} => ~s.cert /\ ~s.retired

WitnessComplete == ~(s.retired /\ s.windowSeen /\ s.suffixSeen)
WitnessExactMultiple == ~(s.rawDone /\ s.windowSeen /\ ~s.suffixSeen /\ Length % Window = 0)
WitnessCrossing == ~(s.phase = "ack" /\ s.filled > s.synced /\ s.windowSeen)
WitnessDirtyCrash == ~s.dirtyCrash
WitnessWindowLoss == ~(s.phase = "poison" /\ s.lostAt = "window" /\ s.synced = 0)
WitnessSuffixLoss == ~(s.phase = "poison" /\ s.lostAt = "suffix" /\ Complete(s.disk) /\ s.tailD = 0)
WitnessTailLoss == ~(s.phase = "poison" /\ s.lostAt = "tail-sync" /\ s.tailD = Length /\ ~s.cert)
WitnessFenceLoss == ~(s.phase = "poison" /\ s.lostAt = "tail-fence" /\ ~s.rawDone /\ ~s.cert)
WitnessCertificateLoss == ~(s.installed /\ s.lostAt = "certificate" /\ s.certAck)
WitnessReuse == ~(s.rawDone /\ s.epoch = 2 /\ s.dirtyReuse /\ Complete(s.disk))
WitnessPartialEarlier == ~(s.phase = "ack" /\ s.windowSeen /\ s.lastWrite < Window /\ s.synced = Window)
=============================================================================
