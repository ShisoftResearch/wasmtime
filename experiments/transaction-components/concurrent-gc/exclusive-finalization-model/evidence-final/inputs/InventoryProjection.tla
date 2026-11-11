------------------------- MODULE InventoryProjection -------------------------
EXTENDS Integers, FiniteSets, TLC
CONSTANTS N, Mutation
VARIABLES image, b, f, bootOK, fullOK, bootLogs, fullLogs
vars == <<image, b, f, bootOK, fullOK, bootLogs, fullLogs>>

\* The two Rust producers use PhysicalInventory, but only the complete scan
\* advances by extent length and checks data/other streams/reserved metadata.
Desc(k, o, a, n, s, h, r) ==
  [kind |-> k, owner |-> o, anchor |-> a, count |-> n,
   seq |-> s, headerOK |-> h, reservedOK |-> r]
Choices(i) == <<
  Desc("free", "none", i, 1, 0, TRUE, TRUE),
  Desc("metadata", "none", i, 1, 0, TRUE, TRUE),
  Desc("log", "control", i, 1, 0, TRUE, TRUE),
  Desc("log", "control", i, 1, 1, TRUE, TRUE),
  Desc("log", "carrier", i, 1, 0, TRUE, TRUE),
  Desc("log", "app", i, 1, 0, TRUE, TRUE),
  Desc("log", "control", i, 1, 0, TRUE, FALSE),
  Desc("log", "control", i, 1, 0, FALSE, TRUE),
  Desc("log", "control", i, 2, 0, TRUE, TRUE),
  Desc("log", "control", i, 1, 2, TRUE, TRUE),
  Desc("data", "app", i, 1, 0, TRUE, TRUE),
  Desc("data", "app", i, 1, 0, FALSE, TRUE),
  Desc("data", "app", 1, 2, 0, TRUE, TRUE),
  Desc("invalid", "none", i, 1, 0, TRUE, TRUE)>>
Disk(i) == Choices(i)[image[i]]
Maintenance(d) == d.kind = "log" /\ d.owner \in {"control", "carrier"}
LogID(i) == [block |-> i, owner |-> Disk(i).owner, seq |-> Disk(i).seq]
\* Generation and scope are copied identically from the same immutable image;
\* distinct block identity already suffices to detect differences here.
Unique(xs) == \A x,y \in xs : (x.owner = y.owner /\ x.seq = y.seq) => x = y
Init == /\ image \in [1..N -> 1..14]
        /\ b = 1 /\ f = 1 /\ bootOK = TRUE /\ fullOK = TRUE
        /\ bootLogs = {} /\ fullLogs = {}
BootStep ==
  /\ b <= N
  /\ LET d == Disk(b)
         relevant == Maintenance(d)
         valid == d.kind # "invalid" /\
           (~relevant \/ (d.anchor = b /\ d.count = 1 /\ d.headerOK /\ d.seq < 2))
     IN /\ bootOK' = (bootOK /\ valid)
        /\ bootLogs' = IF relevant THEN bootLogs \cup {LogID(b)} ELSE bootLogs
  /\ b' = b + 1
  /\ UNCHANGED <<image, f, fullOK, fullLogs>>
FullStep ==
  /\ b = N + 1 /\ f <= N
  /\ LET d == Disk(f)
         skip == d.kind \in {"free", "metadata"}
         extent == f..(f + d.count - 1)
         valid == skip \/
           (d.kind \in {"log", "data"} /\ d.anchor = f /\ d.count > 0 /\
            f + d.count - 1 <= N /\ d.reservedOK /\ d.headerOK /\ d.seq < 2 /\
            \A i \in extent : Disk(i) = d /\
            (d.kind # "log" \/ d.count = 1))
     IN /\ fullOK' = (fullOK /\ valid)
        /\ fullLogs' = IF d.kind = "log" THEN fullLogs \cup {LogID(f)} ELSE fullLogs
        /\ f' = IF skip \/ ~valid THEN f + 1 ELSE f + d.count
  /\ UNCHANGED <<image, b, bootOK, bootLogs>>
Done == b = N + 1 /\ f > N
BootSuccess == bootOK /\ Unique(bootLogs)
FullSuccess == fullOK /\ Unique(fullLogs)
Projection == {x \in fullLogs : x.owner \in {"control", "carrier"}}
\* Mutation models the unsound assumption that a bootstrap inventory is full.
ProjectionSound == Done =>
  IF Mutation = "substitute" THEN (BootSuccess => FullSuccess)
  ELSE (FullSuccess => (BootSuccess /\ bootLogs = Projection))
WitnessDataRejected == ~(Done /\ BootSuccess /\ ~FullSuccess /\
  \E i \in 1..N : Disk(i).kind = "data" /\ ~Disk(i).headerOK)
WitnessSpan == ~(Done /\ FullSuccess /\
  \E i \in 1..N : Disk(i).kind = "data" /\ Disk(i).count = 2)
Next == BootStep \/ FullStep \/ (Done /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
=============================================================================
