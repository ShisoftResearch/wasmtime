--------------------------- MODULE CarrierPacking ---------------------------
EXTENDS Naturals, Sequences, FiniteSets, TLC
CONSTANTS N, Pack, MaxCrashes, Mode, Faults, Big

Min(a,b) == IF a < b THEN a ELSE b
Facts == 1..N
Required == [i \in Facts |->
  [scope |-> 1, batch |-> 1, ordinal |-> i, class |-> 1+((i-1)%2),
   key |-> i, value |-> i, bytes |-> IF Big /\ i=2 THEN 70000 ELSE 16384]]
RECURSIVE Bytes(_), Flatten(_), Partition(_)
Bytes(s) == IF s = <<>> THEN 0 ELSE Head(s).bytes + Bytes(Tail(s))
Flatten(s) == IF s = <<>> THEN <<>> ELSE Head(s) \o Flatten(Tail(s))
\* The cap is on existing RecoveredGcRecord.payload, not a new group frame.
\* 128KiB bounds this finite example only; it is NOT a production format cap.
\* Runtime singletons retain the preexisting u32/native checked-space rules.
Fits(k,n) == Bytes(SubSeq(Required,k,k+n-1)) <= 65536
             \/ (n=1 /\ Required[k].bytes <= 131072)
Take(k) == CHOOSE n \in 1..Min(Pack,N-k+1):
  Fits(k,n) /\ \A m \in 1..Min(Pack,N-k+1): Fits(k,m) => m<=n
Partition(k) == IF k>N THEN <<>> ELSE
  <<SubSeq(Required,k,k+Take(k)-1)>> \o Partition(k+Take(k))
Plan == Partition(1)
Groups == Len(Plan)
Seal == Groups+1
Records == 1..Seal
VARIABLES r, pc, body, lp, visible, acknowledged, selected, oldAlive,
          crashes, online, appends, fences, fault, exposed, authorityAck, exported
vars == <<r,pc,body,lp,visible,acknowledged,selected,oldAlive,
          crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
Mutate(f) == CASE fault="scope" /\ f.ordinal=1 -> [f EXCEPT !.scope=2]
  [] fault="batch" /\ f.ordinal=1 -> [f EXCEPT !.batch=2]
  [] fault="ordinal" /\ f.ordinal=1 -> [f EXCEPT !.ordinal=2]
  [] fault="keys" /\ f.ordinal=3 -> [f EXCEPT !.key=1]
  [] fault="counts" /\ f.ordinal=1 -> [f EXCEPT !.class=2]
  [] fault="digest" /\ f.ordinal=1 -> [f EXCEPT !.value=99]
  [] OTHER -> f
Frames(g) == IF g=Seal THEN <<>> ELSE
  LET s == Plan[g]
      t == IF fault="missing" /\ g=Groups THEN SubSeq(s,1,Len(s)-1)
           ELSE IF fault="empty" /\ g=1 THEN <<>> ELSE s
  IN [i \in 1..Len(t) |-> Mutate(t[i])]
AllFrames == Flatten([g \in 1..Groups |-> Frames(g)])
Trailing(g) == fault="trailing" /\ g=1
OuterSequence(g) == Plan[g][1].ordinal + IF fault="sequence" /\ g=1 THEN 1 ELSE 0
Units(g) == IF g=Seal THEN 2 ELSE
  2*(IF Len(Frames(g))=0 THEN 1 ELSE Len(Frames(g))) + IF Trailing(g) THEN 1 ELSE 0
\* Prefix units distinguish complete frames and interrupted inside-frame writes.
\* The CRC/decoder oracle authenticates a wrapper only at its full body length.
Whole(g) == body[g]=Units(g)
Committed(g) == Whole(g) /\ g \in lp /\ g \in visible
Available == {g \in 1..Groups : Committed(g)}
Observed == Flatten([g \in 1..Groups |-> IF g \in Available THEN Frames(g) ELSE <<>>])
Counts(s) == [c \in 1..2 |-> Cardinality({i \in 1..Len(s): s[i].class=c})]
EnvelopeCounts == IF fault="counts" THEN Counts(Required) ELSE Counts(AllFrames)
\* Exact sequence identity abstracts the existing frame-byte digest without collisions.
EnvelopeDigest == IF fault="digest" THEN Required ELSE AllFrames
ScopeOK == \A i \in 1..Len(Observed): Observed[i].scope=1 /\ Observed[i].batch=1
OrdinalOK == /\ \A i \in 1..Len(Observed): Observed[i].ordinal=i
             /\ \A g \in Available: IF Frames(g) = <<>> THEN FALSE
                                      ELSE OuterSequence(g)=Frames(g)[1].ordinal
FramingOK == \A g \in Available: Len(Frames(g))>0 /\ ~Trailing(g)
TotalOK == Len(Observed)=N
CountsOK == Counts(Observed)=EnvelopeCounts
            /\ EnvelopeCounts[1]+EnvelopeCounts[2]=N
KeysOK == Cardinality({<<Observed[i].class,Observed[i].key>>:
                        i \in 1..Len(Observed)})=Len(Observed)
DigestOK == Observed=EnvelopeDigest
Complete == Available=1..Groups /\ TotalOK /\ Observed=Required /\ ScopeOK /\ OrdinalOK
            /\ FramingOK /\ CountsOK /\ KeysOK /\ DigestOK
Accepted == IF Mode \in {"skip_closure","skip_group"} THEN TRUE ELSE
  /\ TotalOK /\ (Mode="skip_scope" \/ ScopeOK)
  /\ (Mode="skip_ordinal" \/ OrdinalOK)
  /\ (Mode="skip_framing" \/ FramingOK)
  /\ (Mode="skip_counts" \/ CountsOK)
  /\ (Mode="skip_keys" \/ KeysOK)
  /\ (Mode="skip_digest" \/ DigestOK)
Init == /\ r = 1 /\ pc = 0 /\ body = [g \in Records |-> 0]
        /\ lp = {} /\ visible = {} /\ acknowledged = {}
        /\ selected = "old" /\ oldAlive = TRUE /\ crashes = 0
        /\ online = TRUE /\ appends = 0 /\ fences = 0
        /\ fault \in Faults /\ exposed = {} /\ authorityAck = FALSE
        /\ exported = [g \in 1..Groups |-> 0]

\* pc 1/2: body write/flush; 3: body fence acknowledged.
\* pc 4/5: LP write/flush; 6: LP fence acknowledged.
\* pc 7/8: visible-count write/flush; 9: visible-count fence acknowledged.
Start == /\ online /\ r \in Records /\ pc = 0
         /\ pc' = 1
         /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,oldAlive,
                        crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
PersistPrefix == /\ online /\ r \in Records /\ pc \in {1,2}
                 /\ \E n \in (body[r]+1)..Units(r):
                       body' = [body EXCEPT ![r] = n]
                 /\ UNCHANGED <<r,pc,lp,visible,acknowledged,selected,
                                oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FlushBody == /\ online /\ pc = 1 /\ pc' = 2
             /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,
                            oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FenceBody == /\ online /\ pc = 2 /\ pc' = 3
             /\ body' = [body EXCEPT ![r] = Units(r)]
             /\ fences' = fences+1
             /\ UNCHANGED <<r,lp,visible,acknowledged,selected,oldAlive,
                            crashes,online,appends,fault,exposed,authorityAck,exported>>
WriteLP == /\ online /\ pc = 3 /\ pc' = 4 /\ appends' = appends+1
           /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,
                          oldAlive,crashes,online,fences,fault,exposed,authorityAck,exported>>
PersistLP == /\ online /\ pc \in {4,5} /\ r \notin lp
             /\ lp' = lp \cup {r}
             /\ UNCHANGED <<r,pc,body,visible,acknowledged,selected,
                            oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FlushLP == /\ online /\ pc = 4 /\ pc' = 5
           /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,
                          oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FenceLP == /\ online /\ pc = 5 /\ pc' = 6 /\ lp' = lp \cup {r}
           /\ fences' = fences+1
           /\ UNCHANGED <<r,body,visible,acknowledged,selected,oldAlive,
                          crashes,online,appends,fault,exposed,authorityAck,exported>>
WriteVisible == /\ online /\ pc = 6 /\ pc' = 7
                /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,
                               oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
PersistVisible == /\ online /\ pc \in {7,8} /\ r \notin visible
                  /\ visible' = visible \cup {r}
                  /\ UNCHANGED <<r,pc,body,lp,acknowledged,selected,
                                 oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FlushVisible == /\ online /\ pc = 7 /\ pc' = 8
                /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,
                               oldAlive,crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
FenceVisible == /\ online /\ pc = 8 /\ pc' = 9
                /\ visible' = visible \cup {r} /\ fences' = fences+1
                /\ UNCHANGED <<r,body,lp,acknowledged,selected,oldAlive,
                               crashes,online,appends,fault,exposed,authorityAck,exported>>
Ack == /\ online /\ pc=9 /\ acknowledged'=acknowledged \cup {r}
       /\ r'=r+1 /\ pc'=0
       /\ selected'=IF r=Seal /\ Accepted THEN "new" ELSE selected
       /\ authorityAck'=(authorityAck \/ (r=Seal /\ Accepted))
       /\ UNCHANGED <<body,lp,visible,oldAlive,crashes,online,appends,fences,fault,exposed,exported>>
Crash == /\ online /\ crashes < MaxCrashes
         /\ online' = FALSE /\ crashes' = crashes+1 /\ pc' = 0
         /\ UNCHANGED <<r,body,lp,visible,acknowledged,selected,oldAlive,
                        appends,fences,fault,exposed,authorityAck,exported>>
Recover == /\ ~online /\ online'=TRUE
           /\ selected'=IF Committed(Seal) /\ Accepted THEN "new" ELSE "old"
           /\ exposed'=IF Mode="partial_group" THEN
                         {g \in 1..Groups: body[g]>0} ELSE Available
           /\ exported'=[g \in 1..Groups |->
                 IF Mode="first_frame_only" /\ g \in Available THEN 1
                 ELSE IF g \in Available THEN Len(Frames(g)) ELSE 0]
           /\ UNCHANGED <<r,pc,body,lp,visible,acknowledged,oldAlive,
                          crashes,appends,fences,fault,authorityAck>>
Reclaim == /\ oldAlive /\ (selected="new" \/ (Mode="early_reclaim" /\ r>1))
           /\ oldAlive'=FALSE
           /\ UNCHANGED <<r,pc,body,lp,visible,acknowledged,selected,
                          crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
EarlyAck == /\ Mode="early_ack" /\ online /\ r \in Records /\ pc=1
            /\ acknowledged'=acknowledged \cup {r}
            /\ UNCHANGED <<r,pc,body,lp,visible,selected,oldAlive,
                           crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
SkipGroup == /\ Mode="skip_group" /\ online /\ r \in 1..Groups /\ pc=0
             /\ r'=r+1
             /\ UNCHANGED <<pc,body,lp,visible,acknowledged,selected,oldAlive,
                            crashes,online,appends,fences,fault,exposed,authorityAck,exported>>
Next == Start \/ PersistPrefix \/ FlushBody \/ FenceBody \/ WriteLP
        \/ PersistLP \/ FlushLP \/ FenceLP \/ WriteVisible \/ PersistVisible
        \/ FlushVisible \/ FenceVisible \/ Ack \/ Crash \/ Recover \/ Reclaim \/ EarlyAck \/ SkipGroup
Spec == Init /\ [][Next]_vars
TypeOK == /\ r \in 1..(Seal+1) /\ pc \in 0..9
          /\ body \in [Records -> 0..(2*Pack+1)]
          /\ lp \subseteq Records /\ visible \subseteq Records
          /\ acknowledged \subseteq Records /\ selected \in {"old","new"}
          /\ oldAlive \in BOOLEAN /\ online \in BOOLEAN
          /\ crashes \in 0..MaxCrashes /\ appends \in Nat /\ fences \in Nat
          /\ fault \in Faults /\ exposed \subseteq 1..Groups /\ authorityAck \in BOOLEAN
          /\ exported \in [1..Groups -> 0..Pack]
AcknowledgedWhole == \A g \in acknowledged : Committed(g)
Authoritative == selected="new" \/ authorityAck
AcknowledgedAuthorityComplete == authorityAck => Committed(Seal) /\ Complete
NewAuthorityComplete == selected="new" => Committed(Seal) /\ Complete
DurableLPWhole == \A g \in lp: Whole(g)
RecoveryWholeGroups == \A g \in exposed: Committed(g)
RecoveryExactFrames == \A g \in exposed: exported[g]=Len(Frames(g))
AuthorityScope == Authoritative => ScopeOK
AuthorityOrdinals == Authoritative => OrdinalOK
AuthorityDigest == Authoritative => DigestOK
AuthorityCounts == Authoritative => CountsOK
AuthorityKeys == Authoritative => KeysOK
AuthorityFraming == Authoritative => FramingOK
SealAfterGroups == Seal \in visible => Available=1..Groups
GroupBounds == \A g \in 1..Groups:
  Len(Plan[g])>=1 /\ Len(Plan[g])<=Pack
  /\ (Bytes(Plan[g])<=65536 \/ (Len(Plan[g])=1 /\ Bytes(Plan[g])<=131072))
NoCompletedRun == ~(crashes=0 /\ Seal \in acknowledged)
NoRecoveredNew == ~(crashes>0 /\ online /\ selected="new")
NoLostFact == oldAlive \/ (Committed(Seal) /\ Complete)
ExactNoCrashCost == (crashes = 0 /\ Seal \in acknowledged) =>
                     appends = Seal /\ fences = 3*Seal
=============================================================================
