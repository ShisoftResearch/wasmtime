---------------------- MODULE RetirementAuthority ----------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Mode, Restricted, PendingWrites, Fault, Mutation, N, MaxErrors
ASSUME /\ Mode \in {"Full", "Head", "Cached"}
       /\ N \in 2..3 /\ MaxErrors \in 1..2
\* Extents 1..N are obsolete; 1 is the final obsolete LP, others are bodies.
\* Distinct protected extents: seal LP/body, carrier LP/body, copy, resident,
\* and uncovered dependency. All include scope/generation/whole-span identity.
Protected == (N+1)..(N+7)
Extents == 1..(N+7)
Candidates == IF Fault = "CarrierLog" THEN <<N+3, 1, 2>>
              ELSE IF Fault = "CarrierBody" THEN <<N+4, 1, 2>>
              ELSE IF Fault = "SealLog" THEN <<N+1, 1, 2>>
              ELSE IF Fault = "SealBody" THEN <<N+2, 1, 2>>
              ELSE IF Fault = "Copy" THEN <<N+5, 1, 2>>
              ELSE IF Fault = "Resident" THEN <<N+6, 1, 2>>
              ELSE IF Fault = "Uncovered" THEN <<N+7, 1, 2>>
              ELSE IF Fault = "BodyFirst" THEN <<2, 1>>
              ELSE [i \in 1..N |-> i]
VARIABLE s
vars == <<s>>
Init == s = [phase |-> "Poll", next |-> 1, token |-> 0,
  image |-> [e \in Extents |-> 0], disk |-> [e \in Extents |-> 0],
  generation |-> [e \in Extents |-> 1], leased |-> {}, tails |-> {},
  intact |-> TRUE, selected |-> 1, seal |-> 1, envelope |-> 1,
  inventory |-> TRUE, backing |-> TRUE, permit |-> TRUE,
  session |-> TRUE, owner |-> TRUE, excluded |-> TRUE,
  mutated |-> FALSE, gap |-> FALSE, cached |-> TRUE,
  uncertain |-> FALSE, errorCount |-> 0, retried |-> FALSE, blocked |-> FALSE,
  zeroPoll |-> FALSE, harmless |-> FALSE, scans |-> 0,
  committed |-> {}, events |-> {}, bad |-> {}]
Target == Candidates[s.next]
FullValid == /\ s.selected = 1 /\ s.seal = 1 /\ s.envelope = 1
             /\ s.intact /\ s.inventory
             /\ \A e \in Extents : s.image[e] # 1
HeadValid == /\ s.seal = 1 /\ s.envelope = 1
\* Head means re-reading retained exact position/full LP and envelope, NOT
\* finding the current maximum. Adding bootstrap head selection still does
\* not authenticate carrier bodies or unrelated semantic dependencies.
Check == CASE Mode = "Full" -> FullValid
           [] Mode = "Head" -> HeadValid
           [] OTHER -> TRUE
Admission == /\ (s.owner \/ Fault = "Owner")
             /\ (s.permit \/ Fault = "Permit")
             /\ (s.session \/ Fault = "Session")
             /\ (s.backing \/ Fault = "Backing")
             /\ ((s.excluded /\ ~s.gap) \/ Fault = "Gap")
AuthorityNow == /\ s.selected = 1 /\ s.intact
                /\ s.seal = 1 /\ s.envelope = 1
                /\ s.cached

\* A clean poll is atomic w.r.t. foreign primary operations in this model;
\* preparation still covers all inter-poll intervals. Live source leases can
\* change before intent acquisition, but never overlap an acquired intent.
Poll == /\ s.phase = "Poll" /\ s.next <= Len(Candidates)
  /\ LET admitted == Admission /\ (s.token # 0 \/ Check)
     IN s' = [s EXCEPT
       !.phase = IF admitted THEN "Intent" ELSE "Rejected",
       !.retried = @ \/ (admitted /\ s.token # 0 /\ s.uncertain),
       !.scans = IF s.token = 0 /\ Mode = "Full" THEN @+1 ELSE @,
       !.bad = IF admitted /\ ~AuthorityNow THEN @ \cup {"Authority"} ELSE @,
       !.events = @ \cup (IF admitted /\ s.token # 0 THEN {"Retry"} ELSE {})]
ZeroPoll == /\ s.phase = "Poll" /\ ~s.zeroPoll /\ Admission
            /\ (s.token # 0 \/ Check)
            /\ s' = [s EXCEPT !.zeroPoll = TRUE]
Intent == /\ s.phase = "Intent"
  /\ LET can == s.token # 0 \/ Target \notin s.leased \/ Fault = "Lease"
     IN s' = [s EXCEPT
       !.phase = IF can THEN "ValidateExtent" ELSE "Blocked",
       !.token = IF can /\ s.token = 0 THEN Target ELSE @,
       !.blocked = @ \/ ~can,
       !.bad = @ \cup (IF can /\ Target \in s.leased THEN {"Lease"} ELSE {})
         \cup (IF can /\ s.token = 0 /\ s.image[Target] = 1 THEN {"TornAuthority"} ELSE {})]
ValidateExtent == /\ s.phase = "ValidateExtent"
  /\ LET valid == s.generation[Target] = 1 \/ Fault = "Generation"
         tail == Target \in s.tails
     IN s' = [s EXCEPT
       !.phase = IF ~valid THEN "Rejected" ELSE IF tail THEN "Blocked" ELSE "Write",
       !.token = IF tail THEN 0 ELSE @,
       !.blocked = @ \/ tail,
       !.bad = @ \cup
         (IF valid /\ ~tail /\ s.generation[Target] # 1 THEN {"Generation"} ELSE {})
         \cup (IF valid /\ ~tail /\ s.token # Target THEN {"Token"} ELSE {})
         \cup (IF valid /\ ~tail /\ Target \in Protected THEN {"Protection"} ELSE {})
         \cup (IF valid /\ ~tail /\ Target > 1 /\ Target <= N /\ s.disk[1] # 2
               THEN {"Order"} ELSE {})
         \cup (IF valid /\ ~tail /\ ~(s.owner /\ s.permit /\ s.session /\ s.backing)
               THEN {"Admission"} ELSE {})
         \cup (IF valid /\ ~tail /\ (~s.excluded \/ s.gap) THEN {"Continuity"} ELSE {})]
\* 0=active/sealed; 1=mixed span; 2=uniform Retired. A one-block log is
\* written atomically at this abstraction; data extents have two members.
Write == /\ s.phase = "Write"
  /\ s' = [s EXCEPT !.image[Target] = IF Target = 1 \/ s.image[Target] = 2 THEN 2 ELSE 1,
                      !.phase = "Written"]
WriteRest == /\ s.phase = "Written" /\ s.image[Target] = 1
  /\ s' = [s EXCEPT !.image[Target] = 2]
Fence == /\ s.phase = "Written" /\ s.image[Target] = 2
  /\ s' = [s EXCEPT !.disk[Target] = 2, !.phase = "Ack"]
\* Errors may leave any persistence prefix, including uniform Retired with
\* no acknowledged fence. The exact token survives; no fresh scan is run.
Error(d) == /\ s.phase = "Written" /\ s.errorCount < MaxErrors
  /\ d \in {s.disk[Target], s.image[Target]}
  /\ s' = [s EXCEPT !.disk[Target] = d, !.phase = "Poll", !.uncertain = TRUE, !.errorCount = @+1,
       !.events = @ \cup {"IOError"},
       !.token = IF Fault = "SwapToken" THEN N+3 ELSE @,
       !.next = IF Fault = "AdvanceOnError" /\ s.next < Len(Candidates)
                THEN @+1 ELSE @,
       !.bad = IF Fault = "AdvanceOnError" THEN @ \cup {"Token"} ELSE @]
LostAck == /\ s.phase = "Ack" /\ s.errorCount < MaxErrors
  /\ s' = [s EXCEPT !.phase = "Poll", !.uncertain = TRUE, !.errorCount = @+1,
                     !.events = @ \cup {"LostAck"}]
Ack == /\ s.phase = "Ack"
  /\ s' = [s EXCEPT !.committed = @ \cup {Target}, !.token = 0, !.uncertain = FALSE,
       !.next = @+1,
       !.phase = IF s.next = Len(Candidates) THEN "Done" ELSE "Poll"]

\* Backend fence can succeed but registry completion can fail. The exact
\* intent is quarantined; no next candidate or successful report follows.
RegistryFailure == /\ s.phase = "Ack"
  /\ s' = [s EXCEPT !.phase = "Quarantine", !.token = 0,
       !.cached = FALSE, !.events = @ \cup {"RegistryFailure"}]
SkipFence == /\ Fault = "SkipFence" /\ s.phase = "Written"
  /\ s.image[Target] = 2
  /\ s' = [s EXCEPT !.phase = "Ack"]
LeaseRelease == /\ s.phase = "Blocked" /\ s.leased # {}
  /\ s' = [s EXCEPT !.leased = {}, !.phase = "Poll",
                     !.events = @ \cup {"LeaseRelease"}]
TailRelease == /\ s.phase = "Blocked" /\ s.tails # {}
  /\ s' = [s EXCEPT !.tails = {}, !.phase = "Poll",
                     !.events = @ \cup {"TailRelease"}]

\* Real current generic primary capability permits these writes. Restricted
\* is a NEW retirement-only capability / complete call-graph obligation.
PrimaryMutation(m) == /\ s.phase = "Poll" /\ (s.token = 0 \/ PendingWrites) /\ ~s.mutated
  /\ ~Restricted /\ (Mutation = "Any" \/ Mutation = m)
  /\ m \in {"Carrier", "NewHead", "Seal", "Envelope", "Inventory"}
  /\ s' = [s EXCEPT !.mutated = TRUE,
       !.intact = IF m = "Carrier" THEN FALSE ELSE @,
       !.selected = IF m = "NewHead" THEN 2 ELSE @,
       !.seal = IF m = "Seal" THEN 2 ELSE @,
       !.envelope = IF m = "Envelope" THEN 2 ELSE @,
       !.inventory = IF m = "Inventory" THEN FALSE ELSE @]
\* Adversarial stale handles/state; the safe adapter refuses all. These are
\* not claims that real admission permits valid mid-session epoch replacement.
Drift(m) == /\ (s.phase = "Poll" \/ (s.phase = "Intent" /\ m = "Lease")) /\ ~s.mutated
  /\ (s.token = 0 \/ m \in {"Backing", "Permit", "Session", "Owner", "Generation"})
  /\ (Mutation = "Any" \/ Mutation = m)
  /\ m \in {"Backing", "Permit", "Session", "Owner", "Generation", "Lease", "Tail"}
  /\ s' = [s EXCEPT !.mutated = TRUE,
       !.backing = IF m = "Backing" THEN FALSE ELSE @,
       !.permit = IF m = "Permit" THEN FALSE ELSE @,
       !.session = IF m = "Session" THEN FALSE ELSE @,
       !.owner = IF m = "Owner" THEN FALSE ELSE @,
       !.generation[Target] = IF m = "Generation" THEN 2 ELSE @,
       !.leased = IF m = "Lease" THEN {Target} ELSE @,
       !.tails = IF m = "Tail" THEN {Target} ELSE @]
Harmless == /\ s.phase = "Poll" /\ ~s.harmless
  /\ s' = [s EXCEPT !.harmless = TRUE]
\* Faulty drop/reacquire: even identical bytes are not an uninterrupted grant.
Gap == /\ Fault = "Gap" /\ s.phase = "Poll" /\ ~s.gap
  /\ s' = [s EXCEPT !.gap = TRUE]
TornInventory == /\ Fault = "TornInventory" /\ s.phase = "Poll"
  /\ s.token # 0 /\ s.image[Target] = 1
  /\ s' = [s EXCEPT !.token = 0, !.phase = "Intent"]
\* Abandonment is terminal online. Intent is quarantined, not acknowledged.
Abandon == /\ s.phase = "Poll" /\ s.token # 0
  /\ s' = [s EXCEPT !.phase = "Quarantine", !.cached = FALSE, !.token = 0,
                     !.excluded = FALSE, !.events = @ \cup {"Quarantine"}]
Crash(e,d) == /\ e \in Extents /\ d \in s.disk[e]..s.image[e]
  /\ (e \in {1, N+1, N+3} => d \in {s.disk[e], s.image[e]})
  /\ s.phase \notin {"Crash", "Recovered", "Quarantine"}
  /\ s' = [s EXCEPT !.phase = "Crash", !.token = 0,
       !.cached = FALSE, !.excluded = FALSE, !.disk[e] = d,
       !.events = @ \cup {"Crash"}]
Recover == /\ s.phase = "Crash"
  /\ s' = [s EXCEPT !.phase = "Recovered",
       !.events = @ \cup (IF \E e \in Extents : s.disk[e] = 1
                           THEN {"RecoveryReject"} ELSE {"FreshRecoveryRequired"})]
ReuseCursor == /\ Fault = "CrashReuse" /\ s.phase = "Crash"
  /\ s' = [s EXCEPT !.phase = "Poll", !.excluded = TRUE,
                     !.bad = @ \cup {"CrashAuthority"}]
Next == Poll \/ ZeroPoll \/ Intent \/ ValidateExtent \/ Write \/ WriteRest
     \/ Fence \/ RegistryFailure \/ (\E d \in 0..2 : Error(d)) \/ LostAck \/ Ack \/ SkipFence
     \/ LeaseRelease \/ TailRelease \/ (\E m \in {"Carrier", "NewHead", "Seal", "Envelope", "Inventory"} : PrimaryMutation(m))
     \/ (\E m \in {"Backing", "Permit", "Session", "Owner", "Generation", "Lease", "Tail"} : Drift(m)) \/ Harmless
     \/ Gap \/ TornInventory \/ Abandon
     \/ (\E e \in Extents, d \in 0..2 : Crash(e,d)) \/ Recover \/ ReuseCursor
Spec == Init /\ [][Next]_vars
Safety == /\ s.bad = {}
          /\ \A e \in s.committed : s.disk[e] = 2
          /\ \A e \in Protected : s.image[e] = 0 /\ s.disk[e] = 0
          /\ (s.token # 0 => s.phase \notin {"Crash", "Recovered"})
\* If a clean poll is accepted, semantics still agree with the legacy read.
\* Tested separately to distinguish malformed unrelated inventory rejection
\* from selected-authority safety.
SemanticAgreement == s.phase = "Intent" /\ s.token = 0 => FullValid
NoCompletion == s.phase # "Done"
NoRetry == ~s.retried
NoLostAckRetry == ~(s.retried /\ "LostAck" \in s.events)
NoLeaseProgress == ~(s.phase = "Done" /\ "LeaseRelease" \in s.events)
NoTailProgress == ~(s.phase = "Done" /\ "TailRelease" \in s.events)
NoTornReject == "RecoveryReject" \notin s.events
NoFreshRecovery == "FreshRecoveryRequired" \notin s.events
NoQuarantine == s.phase # "Quarantine"
NoPendingRefusal == ~(s.phase = "Rejected" /\ s.token # 0 /\ ~Admission)
NoTornRetry == ~(s.phase = "Intent" /\ s.retried /\
                 (\E e \in Extents : s.token = e /\ s.image[e] = 1))
NoUniformRetry == ~(s.phase = "Intent" /\ s.retried /\
                    (\E e \in Extents : s.token = e /\ s.image[e] = 2))
NoRegistryFailure == "RegistryFailure" \notin s.events
NoTwoErrors == s.errorCount < 2
NoZeroPoll == ~s.zeroPoll
NoHarmlessProgress == ~(s.phase = "Done" /\ s.harmless)
=============================================================================
