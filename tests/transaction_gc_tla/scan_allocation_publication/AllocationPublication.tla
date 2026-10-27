-------------------- MODULE AllocationPublication --------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Span, Initial, Fault, Repair, Conflict, Kind, OldOwner, OldKind
Cells == 0..(Span-1)
Fields == {"stream", "seq", "count", "extent", "kind"}
Fresh == [stream |-> 7, seq |-> 1, count |-> 0, extent |-> Span, kind |-> Kind]
Old == [stream |-> OldOwner, seq |-> 0, count |-> IF Fault="legacyEmptyHeader" THEN 0 ELSE 1, extent |-> Span, kind |-> OldKind]
Meta(st,g) == [state |-> st, gen |-> g,
 owner |-> IF st="F" THEN 0 ELSE 7, head |-> IF st="F" THEN Span ELSE 0,
 len |-> IF st="F" THEN 0 ELSE Span, kind |-> IF st="F" THEN "free" ELSE Kind]
OldMeta == [state |-> "R", gen |-> 0, owner |-> OldOwner,
 head |-> 0, len |-> Span, kind |-> OldKind]
ValidRetired(m) ==
 /\ m.state="R" /\ m.gen=0
 /\ m.owner \in {7,8,9} /\ m.kind \in {"log","data","undo"}
 /\ m.head=0 /\ m.len=Span /\ (m.kind="log" => Span=1 \/ Fault="ignoreOldLogGeometry")
Uniform(d,st) == IF st="R" THEN ValidRetired(d[0]) /\ (\A b \in Cells: d[b]=d[0])
 ELSE \A b \in Cells: d[b]=Meta(st,d[0].gen)
Reusable(d) == Uniform(d,"R") \/ Uniform(d,"F")
Active(d) == Uniform(d,"A")
HeaderShape(h) == h.stream=7 /\ h.seq=1 /\ h.extent=Span /\ h.kind=Kind /\ (Kind="log" => Span=1)
Repairable(d,h) ==
 /\ (\E b \in Cells: d[b]=Meta("A",1))
 /\ h.stream=7 /\ h.extent=Span /\ h.kind=Kind /\ (Kind="log" => Span=1) /\ h.count=0
 /\ ((\A b \in Cells: d[b] \in {Meta("A",1),Meta("F",1)})
       \/ (\E old \in Cells: ValidRetired(d[old]) /\
            (\A b \in Cells: d[b] \in {Meta("A",1),d[old]}))
       \/ (Fault="mixRetiredIdentities" /\ (\A b \in Cells: d[b]=Meta("A",1) \/ ValidRetired(d[b]))))
VARIABLE s
vars == <<s>>
Base == [b \in Cells |-> IF Initial="retired" THEN OldMeta ELSE Meta("F",1)]
Partial == [Base EXCEPT ![0]=Meta("A",1)]
Image == CASE Conflict="none" -> Base
 [] Conflict="owner" -> [Partial EXCEPT ![0].owner=8]
 [] Conflict="generation" -> [Partial EXCEPT ![Span-1].gen=2]
 [] Conflict="extent" -> [Partial EXCEPT ![Span-1].len=Span+1]
 [] Conflict="kind" -> [Partial EXCEPT ![0].kind="foreign"]
 [] Conflict="freeOwner" -> [[b \in Cells |-> IF b=0 THEN Meta("A",1) ELSE Meta("F",1)] EXCEPT ![Span-1].owner=8]
 [] Conflict="freeKind" -> [[b \in Cells |-> IF b=0 THEN Meta("A",1) ELSE Meta("F",1)] EXCEPT ![Span-1].kind="foreign"]
 [] Conflict="oldOwnerConflict" -> [Partial EXCEPT ![Span-1].owner=IF OldOwner=8 THEN 9 ELSE 8]
 [] Conflict="oldKindConflict" -> [Partial EXCEPT ![Span-1].kind=IF OldKind="data" THEN "undo" ELSE "data"]
 [] Conflict="sealed" -> [Partial EXCEPT ![0].state="S"]
 [] Conflict="mixed" -> [Partial EXCEPT ![1]=Meta("F",1)]
 [] OTHER -> Partial
Init == s = [phase |-> IF Conflict="none" THEN "ready" ELSE "recover",
   ram |-> Image, disk |-> Image,
   hr |-> IF Conflict="none" THEN Old ELSE Fresh,
   hd |-> IF Conflict="none" THEN Old ELSE Fresh,
   neighborOverlap |-> Conflict="neighbor",
   linkR |-> FALSE, linkD |-> FALSE, dataR |-> FALSE, dataD |-> FALSE,
   lpR |-> FALSE, lpD |-> FALSE, headerAck |-> FALSE, spanAck |-> FALSE,
   cleanupAck |-> FALSE, oldAuthority |-> TRUE, targetGen |-> 1,
   attempts |-> 0, crashes |-> 0, done |-> FALSE, rejected |-> FALSE,
   admitted |-> FALSE, evidence |-> {}, violated |-> {}, repairWrites |-> 0]
Begin ==
 /\ s.phase="ready" /\ s.attempts<3 /\ Reusable(s.disk)
 /\ s'=[s EXCEPT !.phase="header", !.attempts=@+1,
     !.targetGen=IF Uniform(s.disk,"R") THEN s.disk[0].gen+1 ELSE s.disk[0].gen,
     !.headerAck=FALSE, !.spanAck=FALSE, !.cleanupAck=FALSE]
WriteHeader ==
 /\ s.phase="header"
 /\ s'=[s EXCEPT !.hr=Fresh, !.phase="headerFence"]
PersistHeader(f) ==
 /\ ~s.done /\ s.hr[f]#s.hd[f]
 /\ s'=[s EXCEPT !.hd[f]=s.hr[f]]
FenceHeader ==
 /\ s.phase="headerFence" /\ (s.hd=Fresh \/ Fault="skipHeaderFence")
 /\ s'=[s EXCEPT !.headerAck=TRUE, !.phase="metadata"]
WriteActive(b) ==
 /\ s.phase="metadata" /\ s.ram[b]#Meta("A",s.targetGen)
 /\ s'=[s EXCEPT !.ram[b]=Meta("A",s.targetGen)]
PersistMeta(b) ==
 /\ ~s.done /\ s.ram[b]#s.disk[b]
 /\ s'=[s EXCEPT !.disk[b]=s.ram[b]]
FenceSpan ==
 /\ s.phase="metadata" /\ Active(s.ram)
 /\ (s.ram=s.disk \/ Fault="skipSpanFence")
 /\ s'=[s EXCEPT !.phase="link", !.spanAck=TRUE]
WriteLink ==
 /\ s.phase="link"
 /\ s'=[s EXCEPT !.linkR=TRUE, !.phase="linkFence"]
PersistLink ==
 /\ ~s.done /\ s.linkR#s.linkD
 /\ s'=[s EXCEPT !.linkD=s.linkR]
FenceLink ==
 /\ s.phase="linkFence" /\ s.linkD
 /\ s'=[s EXCEPT !.phase="data"]
WriteData ==
 /\ s.phase="data"
 /\ s'=[s EXCEPT !.dataR=TRUE, !.phase="dataFence"]
PersistData ==
 /\ ~s.done /\ s.dataR#s.dataD
 /\ s'=[s EXCEPT !.dataD=s.dataR]
FenceData ==
 /\ s.phase="dataFence" /\ (s.dataD \/ Fault="lpBeforeData")
 /\ s'=[s EXCEPT !.phase="lp"]
WriteLP ==
 /\ s.phase="lp"
 /\ s'=[s EXCEPT !.lpR=TRUE, !.phase="lpCount"]
PersistLP ==
 /\ ~s.done /\ s.lpR#s.lpD
 /\ s'=[s EXCEPT !.lpD=s.lpR]
\* Count makes an LP discoverable. Fence the record contents first in this
\* abstraction; arbitrary torn LP/CRC handling is a separate storage obligation.
WriteCount ==
 /\ s.phase="lpCount" /\ (s.lpD \/ Fault="countBeforeLP")
 /\ s'=[s EXCEPT !.hr.count=1, !.phase="publishFence"]
AckPublish ==
 /\ s.phase="publishFence" /\ s.hr=s.hd /\ s.lpD /\ s.dataD
 /\ s'=[s EXCEPT !.done=TRUE, !.admitted=TRUE, !.phase="done"]
\* Deliberately wrong write order: allow Active to persist over old header bytes.
EarlyActive ==
 /\ Fault \in {"activeBeforeHeader","legacyEmptyHeader"} /\ s.phase="header"
 /\ s'=[s EXCEPT !.ram[0]=Meta("A",s.targetGen)]
EarlyLink ==
 /\ Fault="linkBeforeSpan" /\ s.phase="metadata"
 /\ s'=[s EXCEPT !.linkR=TRUE]
LoseOld ==
 /\ Fault="discardOldAuthority" /\ s.phase="header"
 /\ s'=[s EXCEPT !.oldAuthority=FALSE]
Crash ==
 /\ ~s.done /\ s.crashes<2
 /\ s'=[s EXCEPT !.ram=s.disk, !.hr=s.hd, !.linkR=s.linkD,
     !.dataR=s.dataD, !.lpR=s.lpD, !.phase="recover", !.crashes=@+1,
     !.headerAck=FALSE, !.spanAck=FALSE, !.cleanupAck=FALSE,
     !.evidence=@ \cup (IF Reusable(s.disk) /\ s.hd=Fresh THEN {"headerOnly"} ELSE {})
       \cup (IF ~Reusable(s.disk) /\ ~Active(s.disk) THEN {"partial"} ELSE {})
       \cup (IF Active(s.disk) /\ s.hd=Fresh /\ ~s.linkD THEN {"orphan"} ELSE {})
       \cup (IF s.hd.count=1 /\ s.lpD /\ s.dataD THEN {"lostAck"} ELSE {})]
Recover ==
 /\ s.phase="recover"
 /\ LET repair == Repair="complete" /\ (~s.neighborOverlap \/ Fault="skipGlobalPreflight") /\ ~Reusable(s.disk) /\ ~Active(s.disk)
              /\ ~s.linkD /\ Repairable(s.disk,s.hd)
        valid == Reusable(s.disk) \/ (Active(s.disk) /\ HeaderShape(s.hd))
        commit == Active(s.disk) /\ HeaderShape(s.hd) /\ s.hd.count=1 /\ s.lpD /\ s.dataD
        reject == ~repair /\ (s.neighborOverlap \/ ~valid \/ (s.linkD /\ ~Active(s.disk))
          \/ (Active(s.disk) /\ s.hd.count=1 /\ ~(s.lpD /\ s.dataD)))
    IN s'=[s EXCEPT
      !.phase=IF repair THEN "repair" ELSE IF reject THEN "done" ELSE IF commit THEN "done" ELSE
        IF Reusable(s.disk) THEN "ready" ELSE IF s.linkD THEN "data" ELSE "cleanup",
      !.done=reject \/ commit, !.rejected=reject, !.admitted=commit,
      !.targetGen=IF repair THEN 1 ELSE s.disk[0].gen,
      !.evidence=@ \cup (IF reject THEN {"rejected"} ELSE {})
        \cup (IF repair THEN {"repair"} ELSE {})
        \cup (IF ~reject /\ s.linkD /\ ~commit THEN {"linkedResume"} ELSE {})]
RepairOne(b) ==
 /\ s.phase="repair" /\ s.ram[b]#Meta("A",1)
 /\ s'=[s EXCEPT !.ram[b]=Meta("A",1), !.repairWrites=@+1]
FenceRepair ==
 /\ s.phase="repair" /\ Active(s.ram) /\ s.ram=s.disk
 /\ s'=[s EXCEPT !.phase="link", !.spanAck=TRUE, !.evidence=@ \cup {"repairFenced"}]
\* Only fully coherent UNLINKED empty allocation is orphan-cleanup eligible.
\* Identity/generation are preserved. Partial allocation remains a rejection.
Cleanup(b) ==
 /\ s.phase="cleanup" /\ s.ram[b].state#"F"
 /\ s'=[s EXCEPT !.ram[b]=Meta("F",IF Fault="resetGeneration" THEN 0 ELSE s.ram[b].gen)]
FenceCleanup ==
 /\ s.phase="cleanup" /\ Uniform(s.ram,"F")
 /\ (s.ram=s.disk \/ Fault="reuseBeforeCleanupFence")
 /\ s'=[s EXCEPT !.phase="ready", !.cleanupAck=s.ram=s.disk,
     !.violated=@ \cup (IF s.ram#s.disk THEN {"cleanupFence"} ELSE {}),
     !.evidence=@ \cup {"cleaned"}]
IgnorePartial ==
 /\ Fault="acceptPartialSpan" /\ s.phase="recover" /\ ~Reusable(s.disk) /\ ~Active(s.disk)
 /\ s'=[s EXCEPT !.admitted=TRUE, !.done=TRUE, !.phase="done"]
Step == Begin \/ WriteHeader \/ (\E f \in Fields: PersistHeader(f)) \/ FenceHeader
 \/ (\E b \in Cells: WriteActive(b) \/ PersistMeta(b) \/ Cleanup(b) \/ RepairOne(b))
 \/ FenceSpan \/ WriteLink \/ PersistLink \/ FenceLink \/ WriteData \/ PersistData
 \/ FenceData \/ WriteLP \/ PersistLP \/ WriteCount \/ AckPublish \/ EarlyActive
 \/ EarlyLink \/ LoseOld \/ Recover \/ FenceRepair \/ FenceCleanup \/ IgnorePartial
Spec == Init /\ [][Step \/ Crash]_vars
FairSpec == Spec /\ WF_vars(Step)
EventuallyTerminal == <>s.done
TypeOK ==
 /\ s.crashes \in 0..2 /\ s.attempts \in 0..3
 /\ DOMAIN s.disk=Cells /\ DOMAIN s.ram=Cells
 /\ \A b \in Cells: s.disk[b].gen \in 0..2 /\ s.ram[b].gen \in 0..2
Safe ==
 /\ (Conflict#"none" => s.disk=Image /\ s.ram=Image /\ ~s.admitted /\ s.repairWrites=0)
 /\ s.oldAuthority /\ s.violated={}
 /\ ((\E b \in Cells: s.disk[b].state="A") => HeaderShape(s.hd))
 /\ ((\E b \in Cells: s.disk[b].state="A") /\ s.hd.count=1 => s.lpD)
 /\ (s.linkD => Active(s.disk) /\ HeaderShape(s.hd))
 /\ (s.lpD => s.dataD)
 /\ (s.admitted => Active(s.disk) /\ HeaderShape(s.hd) /\ s.lpD /\ s.dataD)
 /\ (\A b \in Cells: s.disk[b].state="A" => s.disk[b].gen>0)
ConflictRejectedWithoutMutation == Conflict#"none" =>
 s.disk=Image /\ s.ram=Image /\ ~s.admitted /\ s.repairWrites=0 /\ s.oldAuthority
NoConflictRejected == ~(s.done /\ s.rejected /\ Conflict#"none" /\ s.disk=Image)
NoCrossIdentityReuse == ~(s.done /\ s.admitted /\ Initial="retired" /\ (OldOwner#7 \/ OldKind#Kind))
NoCrossIdentityPartialRepair == ~(s.done /\ s.admitted /\ "repairFenced" \in s.evidence /\ (OldOwner#7 \/ OldKind#Kind))
RepairUsesFreshHeader == s.repairWrites>0 => HeaderShape(s.hd)
NoPartialRepaired == ~(s.done /\ s.admitted /\ "partial" \in s.evidence /\ "repairFenced" \in s.evidence)
NoSuffixAnchor == ~(s.phase="repair" /\ s.disk[0].state#"A" /\ (\E b \in Cells: s.disk[b].state="A"))
NoHeadAnchor == ~(s.phase="repair" /\ s.disk[0].state="A" /\ ~Active(s.disk))
NoRepairRestart == ~(s.done /\ s.admitted /\ s.crashes=2 /\ s.repairWrites>0)
NoHeaderOnlyReuse == ~(s.done /\ s.admitted /\ s.attempts>=2 /\ "headerOnly" \in s.evidence)
NoOrphanReuse == ~(s.done /\ s.admitted /\ s.attempts>=2 /\ "cleaned" \in s.evidence)
NoPartialRejected == ~(s.done /\ s.rejected /\ "partial" \in s.evidence /\ s.oldAuthority)
NoLostAck == ~(s.done /\ s.admitted /\ "lostAck" \in s.evidence)
NoLinkedResume == ~(s.done /\ s.admitted /\ "linkedResume" \in s.evidence)
NoRepeatedRestart == ~(s.done /\ s.admitted /\ s.crashes=2 /\ s.attempts=3)
NoUnfencedHeader == ~(s.phase="headerFence" /\ s.hr#s.hd /\ Reusable(s.disk))
NoPartialHeader == ~(s.phase="headerFence" /\ s.hd#Fresh /\ s.hd#Old)
=============================================================================
