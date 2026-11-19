---------------------------- MODULE InPlaceMvccRedo ----------------------------
(* Redo + MVCC (step 6b), before implementation: the Redo variant of
   InPlaceMvcc.tla.  See README.md, section "Redo + MVCC".

   An in-place commit does not touch the home: it registers a pending
   `Bytes(after)` entry above the store chain (register_after_image), logs the
   image durably at the commit point, and a later install writes the home and
   flips the entry to InHome.  Out-of-place publications and creations go to
   the MVCC domains; an out-of-place publication of a store-chained object is
   also registered in the store (6a's FixRegisterOop): the newest InHome entry
   is frozen into Bytes(home) and a pending InHome entry for the new record is
   pushed.  New domains chains are stamped max(baseline, store newest) (6a's
   FixDomainBaseline).

   `home[o]` is the object's current record, `rec[o]` its identity (it changes
   with every out-of-place publication).  Stamps are 1..MaxCommits; values are
   unique writer ids; NONE means the object does not exist. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Objs, InitObjs, Writers, Readers,
          MaxCommits, MaxAborts, MaxCrashes, MaxRebases, MaxBegins, MaxGcPins,
          BugInstallIgnoresSnapshots, BugInstallIgnoresEPin, BugInstallAfterOop,
          BugCertIgnoresUninstalled, BugReplayOldest, BugReplayIgnoresRecord,
          BugMarkerReadsHome, BugNoFreeze, BugAfterBaselineZero, BugNoDomainBaseline,
          CodeMarkerBailsNotVisible, BugUnlimitedRelease, BugAbortFlipsHead

ASSUME InitObjs \subseteq Objs

NONE  == 90
NOVAL == 91
HB    == 92    \* InHome: "the current record holds this version"
ERR   == 93
NOPIN == 99
PEND  == 100
MaxValues == MaxCommits + MaxAborts

VARIABLES clock, base, phase, nid, nb, ab, cr, rb, gn,
          home, rec, ulog, rlog, hist,   \* durable (hist is the ground truth)
          sch, dch,                      \* RAM: store chains, domains chains
          w, pin, gpin, ehome, erec,     \* writers, snapshot readers, GC E pin
          snapBad, certBad, recBad, instBad, gcBad,
          wUninstRead, wPartial, wOopOverUninst, wReplay, wReplaySkip, wMarkerUninst,
          wConflictUninst

vars == <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, sch, dch,
          w, pin, gpin, ehome, erec, snapBad, certBad, recBad, instBad, gcBad,
          wUninstRead, wPartial, wOopOverUninst, wReplay, wReplaySkip, wMarkerUninst,
          wConflictUninst>>
flags == <<snapBad, certBad, recBad, instBad, gcBad, wUninstRead, wPartial, wOopOverUninst,
           wReplay, wReplaySkip, wMarkerUninst, wConflictUninst>>
gcvars == <<gn, gpin, ehome, erec>>

IdleW == [ph |-> "idle", o |-> CHOOSE o \in Objs : TRUE, k |-> "none", s |-> 0, v |-> 0]

Max(a, b) == IF a >= b THEN a ELSE b
MinS(S) == CHOOSE x \in S : \A y \in S : x <= y
MaxS(S) == CHOOSE x \in S : \A y \in S : y <= x

\* ------------------------------------------------------------ ground truth
AsOf(o, s) == LET idx == {i \in 1..Len(hist[o]) : hist[o][i].st <= s}
              IN IF idx = {} THEN NONE ELSE hist[o][MaxS(idx)].v
LastSt(o) == IF hist[o] = <<>> THEN 0 ELSE hist[o][Len(hist[o])].st
LastV(o)  == IF hist[o] = <<>> THEN NONE ELSE hist[o][Len(hist[o])].v

\* ------------------------------------------------------------ chains (newest first)
Vis(ch, s) == LET idx == {i \in 1..Len(ch) : ch[i].st <= s}
              IN IF idx = {} THEN 0 ELSE MinS(idx)
NewestSt(ch) == IF Vis(ch, PEND - 1) = 0 THEN 0 ELSE ch[Vis(ch, PEND - 1)].st
SN(o) == NewestSt(sch[o])
DN(o) == NewestSt(dch[o])
\* newest committed InHome entry (what the current record holds)
HIdx(ch) == LET idx == {i \in 1..Len(ch) : ch[i].b = HB /\ ch[i].st # PEND}
            IN IF idx = {} THEN 0 ELSE MinS(idx)
SNInstalled(o) == IF HIdx(sch[o]) = 0 THEN 0 ELSE sch[o][HIdx(sch[o])].st
\* an uninstalled image: committed Bytes that is not a frozen copy
Uninst(e) == e.st # PEND /\ e.b # HB /\ ~e.fz

\* latest_committed_timestamp(Object), counting uninstalled images
Latest(o) == Max(base, Max(DN(o), IF BugCertIgnoresUninstalled THEN SNInstalled(o) ELSE SN(o)))

\* the newest committed version (the domains' `current()` under Redo must
\* return it: the home may still hold an older one)
CurV(o) == IF Vis(sch[o], PEND - 1) # 0 /\ sch[o][Vis(sch[o], PEND - 1)].b # HB
           THEN sch[o][Vis(sch[o], PEND - 1)].b ELSE home[o]

RECURSIVE PruneR(_, _, _)
PruneR(ch, h, kept) ==
  IF ch = <<>> THEN <<>>
  ELSE IF Head(ch).st > h THEN <<Head(ch)>> \o PruneR(Tail(ch), h, kept)
  ELSE IF ~kept THEN <<Head(ch)>> \o PruneR(Tail(ch), h, TRUE)
  ELSE PruneR(Tail(ch), h, kept)

Stamp(ch, t) == [i \in 1..Len(ch) |-> IF ch[i].st = PEND THEN [ch[i] EXCEPT !.st = t] ELSE ch[i]]
SE(st, b, fz) == [st |-> st, b |-> b, fz |-> fz]

\* ------------------------------------------------------------ pins
Active(x) == w[x].ph # "idle"
SnapPins == {pin[r] : r \in {q \in Readers : pin[q] # NOPIN}} \cup {w[x].s : x \in {y \in Writers : Active(y)}}
GPins == IF gpin = NOPIN THEN {} ELSE {gpin}
AllPins == SnapPins \cup GPins
HorizonOf(S) == IF S = {} THEN clock ELSE MinS(S)
\* coordinator horizon (release): snapshots only
SnapHorizon == HorizonOf(SnapPins)
\* store pin (prune, install): min(snapshot horizon, E pin)
StorePins == (IF BugInstallIgnoresSnapshots THEN {} ELSE SnapPins)
             \cup (IF BugInstallIgnoresEPin THEN {} ELSE GPins)

Locked(o) == \E y \in Writers : w[y].ph \in {"prepared", "written"} /\ w[y].o = o

\* ------------------------------------------------------------ reads
Sel(o, s) ==
  LET si == Vis(sch[o], s)
      di == Vis(dch[o], s)
      dv == IF di = 0 THEN NONE ELSE dch[o][di].v
  IN IF sch[o] = <<>>
     THEN [k |-> "unowned", v |-> IF dch[o] # <<>> THEN dv ELSE home[o]]
     ELSE IF si = 0
     THEN [k |-> IF di # 0 THEN "domains" ELSE "missing", v |-> dv]
     ELSE IF di # 0 /\ dch[o][di].st > sch[o][si].st
     THEN [k |-> "domains", v |-> dv]
     ELSE IF sch[o][si].b = HB
     THEN [k |-> "home", v |-> home[o]]
     ELSE [k |-> IF sch[o][si].fz THEN "frozen" ELSE "uninstalled", v |-> sch[o][si].b]

\* GC marker E read (read_bytes(id, E)); NoChain reads the record E saw.
\* NotVisible: the code bails (CodeMarkerBailsNotVisible); the rule reads the
\* mapped E record, because a chain whose oldest stamp is above E was started
\* after E for a record that E's version is not in, or over an unchanged record.
Marker(o, s) ==
  IF sch[o] = <<>> THEN ehome[o]
  ELSE LET si == Vis(sch[o], s)
       IN IF si = 0 THEN (IF CodeMarkerBailsNotVisible THEN ERR ELSE ehome[o])
          ELSE IF sch[o][si].b = HB THEN home[o]
          ELSE IF BugMarkerReadsHome /\ ~sch[o][si].fz THEN home[o]
          ELSE sch[o][si].b

\* ------------------------------------------------------------ init
Init ==
  /\ clock = 0 /\ base = 0 /\ phase = "up" /\ nid = 0 /\ nb = 0 /\ ab = 0 /\ cr = 0 /\ rb = 0
  /\ gn = 0
  /\ home = [o \in Objs |-> IF o \in InitObjs THEN 0 ELSE NONE]
  /\ rec = [o \in Objs |-> 0]
  /\ ulog = [o \in Objs |-> NOVAL]
  /\ rlog = [o \in Objs |-> <<>>]
  /\ hist = [o \in Objs |-> IF o \in InitObjs THEN <<[st |-> 0, v |-> 0]>> ELSE <<>>]
  /\ sch = [o \in Objs |-> <<>>]
  /\ dch = [o \in Objs |-> <<>>]
  /\ w = [x \in Writers |-> IdleW]
  /\ pin = [r \in Readers |-> NOPIN]
  /\ gpin = NOPIN /\ ehome = home /\ erec = rec
  /\ snapBad = FALSE /\ certBad = FALSE /\ recBad = FALSE /\ instBad = FALSE /\ gcBad = FALSE
  /\ wUninstRead = FALSE /\ wPartial = FALSE /\ wOopOverUninst = FALSE /\ wReplay = FALSE
  /\ wReplaySkip = FALSE /\ wMarkerUninst = FALSE /\ wConflictUninst = FALSE

\* ------------------------------------------------------------ registration
Pred(o) == IF BugAfterBaselineZero THEN 0 ELSE Max(base, Max(DN(o), SN(o)))

\* register_after_image_at: a new chain is [(pending, after), (pred, InHome)].
RegisterAfter(o, v) ==
  IF sch[o] = <<>> THEN <<SE(PEND, v, FALSE), SE(Pred(o), HB, FALSE)>>
  ELSE <<SE(PEND, v, FALSE)>> \o sch[o]

\* Out-of-place publication of a store-chained object: freeze the newest
\* committed InHome entry into Bytes(current record), push a pending InHome.
RegisterOop(o) ==
  IF sch[o] = <<>> THEN <<>>
  ELSE LET i == HIdx(sch[o])
           frozen == IF i = 0 \/ BugNoFreeze THEN sch[o]
                     ELSE [sch[o] EXCEPT ![i] = SE(sch[o][i].st, home[o], TRUE)]
       IN <<SE(PEND, HB, FALSE)>> \o frozen

DomBaseSt(o) == IF BugNoDomainBaseline THEN base ELSE Max(base, SN(o))
DomPush(o, v, k) ==
  IF dch[o] = <<>>
  THEN IF k = "create" THEN <<[st |-> PEND, v |-> v]>>
       ELSE <<[st |-> PEND, v |-> v], [st |-> DomBaseSt(o), v |-> CurV(o)]>>
  ELSE <<[st |-> PEND, v |-> v]>> \o dch[o]

\* ------------------------------------------------------------ writers
WBegin(x) ==
  /\ phase = "up" /\ w[x].ph = "idle" /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ w' = [w EXCEPT ![x] = [IdleW EXCEPT !.ph = "begun", !.s = clock]]
  /\ UNCHANGED <<clock, base, phase, nid, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch, pin,
                 gcvars, flags>>

WEnd(x) ==
  /\ phase = "up" /\ w[x].ph = "begun"
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch,
                 pin, gcvars, flags>>

CertFail(x, o) ==
  /\ phase = "up" /\ w[x].ph = "begun" /\ ~Locked(o) /\ hist[o] # <<>>
  /\ Latest(o) > w[x].s
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ wConflictUninst' = (wConflictUninst \/ Max(base, Max(DN(o), SNInstalled(o))) <= w[x].s)
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch,
                 pin, gcvars, snapBad, certBad, recBad, instBad, gcBad, wUninstRead, wPartial,
                 wOopOverUninst, wReplay, wReplaySkip, wMarkerUninst>>

Prepare(x, o, k) ==
  /\ phase = "up" /\ w[x].ph = "begun" /\ ~Locked(o) /\ nid < MaxValues
  /\ IF k = "create" THEN hist[o] = <<>> /\ home[o] = NONE /\ dch[o] = <<>> /\ sch[o] = <<>>
     ELSE hist[o] # <<>> /\ Latest(o) <= w[x].s
  /\ certBad' = (certBad \/ (k # "create" /\ LastSt(o) > w[x].s))
  /\ nid' = nid + 1
  \* in place: nothing is written before the commit point
  /\ w' = [w EXCEPT ![x] = [ph |-> IF k = "inplace" THEN "written" ELSE "prepared",
                            o |-> o, k |-> k, s |-> w[x].s, v |-> nid + 1]]
  /\ CASE k = "inplace" ->
            /\ sch' = [sch EXCEPT ![o] = RegisterAfter(o, nid + 1)]
            /\ UNCHANGED <<dch, wOopOverUninst>>
       [] k = "oop" ->
            /\ sch' = [sch EXCEPT ![o] = RegisterOop(o)]
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
            /\ wOopOverUninst' = (wOopOverUninst \/ \E i \in 1..Len(sch[o]) : Uninst(sch[o][i]))
       [] k = "create" ->
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
            /\ UNCHANGED <<sch, wOopOverUninst>>
  /\ UNCHANGED <<clock, base, phase, nb, ab, cr, rb, home, rec, ulog, rlog, hist, pin, gcvars,
                 snapBad, recBad, instBad, gcBad, wUninstRead, wPartial, wReplay, wReplaySkip,
                 wMarkerUninst, wConflictUninst>>

\* Out of place / create, before the commit point: the new record is written;
\* the object table mapping (abstracted as ulog) becomes durable at commit.
Write(x) ==
  /\ phase = "up" /\ w[x].ph = "prepared"
  /\ ulog' = [ulog EXCEPT ![w[x].o] = home[w[x].o]]
  /\ home' = [home EXCEPT ![w[x].o] = w[x].v]
  /\ w' = [w EXCEPT ![x].ph = "written"]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, rec, rlog, hist, sch, dch, pin, gcvars,
                 flags>>

\* Commit point: one record stamps both chains; in place, the redo image is
\* durable (tagged with the record it belongs to); out of place, the new
\* record becomes the object's record.
Commit(x) ==
  /\ phase = "up" /\ w[x].ph = "written" /\ clock < MaxCommits
  /\ LET o == w[x].o IN
     /\ clock' = clock + 1
     /\ hist' = [hist EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> w[x].v])]
     /\ sch' = [sch EXCEPT ![o] = Stamp(@, clock + 1)]
     /\ dch' = [dch EXCEPT ![o] = Stamp(@, clock + 1)]
     /\ IF w[x].k = "inplace"
        THEN /\ rlog' = [rlog EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> w[x].v, r |-> rec[o]])]
             /\ UNCHANGED <<rec, ulog>>
        ELSE /\ rec' = [rec EXCEPT ![o] = @ + 1]
             /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
             /\ UNCHANGED rlog
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<base, phase, nid, nb, ab, cr, rb, home, pin, gcvars, flags>>

\* Abort of an out-of-place publication: the frozen entry is the current
\* record's version again.
\* BugAbortFlipsHead: reuse abort_pre_image_locked, which flips the head
\* (under Redo possibly an uninstalled image) instead of the frozen entry.
Unfreeze(ch) ==
  IF BugAbortFlipsHead
  THEN IF ch # <<>> /\ ch[1].b # HB /\ ~(\E i \in 1..Len(ch) : ch[i].b = HB)
       THEN [ch EXCEPT ![1] = SE(ch[1].st, HB, FALSE)] ELSE ch
  ELSE IF \E i \in 1..Len(ch) : ch[i].b = HB THEN ch
  ELSE LET fi == {i \in 1..Len(ch) : ch[i].fz}
       IN IF fi = {} THEN ch ELSE [ch EXCEPT ![MinS(fi)] = SE(ch[MinS(fi)].st, HB, FALSE)]

Abort(x) ==
  /\ phase = "up" /\ w[x].ph \in {"prepared", "written"} /\ ab < MaxAborts
  /\ ab' = ab + 1
  /\ LET o == w[x].o IN
     /\ IF w[x].ph = "written" /\ w[x].k # "inplace"
        THEN /\ home' = [home EXCEPT ![o] = ulog[o]]
             /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
        ELSE UNCHANGED <<home, ulog>>
     /\ sch' = [sch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN Unfreeze(Tail(@)) ELSE @]
     /\ dch' = [dch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN Tail(@) ELSE @]
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, phase, nid, nb, cr, rb, rec, rlog, hist, pin, gcvars, flags>>

\* ------------------------------------------------------------ readers
RBegin(r) ==
  /\ phase = "up" /\ pin[r] = NOPIN /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ pin' = [pin EXCEPT ![r] = clock]
  /\ UNCHANGED <<clock, base, phase, nid, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch, w,
                 gcvars, flags>>

REnd(r) ==
  /\ phase = "up" /\ pin[r] # NOPIN
  /\ pin' = [pin EXCEPT ![r] = NOPIN]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch, w,
                 gcvars, flags>>

Read(r, o) ==
  /\ phase = "up" /\ pin[r] # NOPIN
  /\ LET s == Sel(o, pin[r]) IN
     /\ snapBad' = (snapBad \/ s.v # AsOf(o, pin[r]))
     /\ wUninstRead' = (wUninstRead \/ (s.k = "uninstalled" /\ pin[r] < LastSt(o)))
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch, w,
                 pin, gcvars, certBad, recBad, instBad, gcBad, wPartial, wOopOverUninst, wReplay,
                 wReplaySkip, wMarkerUninst, wConflictUninst>>

\* ------------------------------------------------------------ GC E pin
GcPin ==
  /\ phase = "up" /\ gpin = NOPIN /\ gn < MaxGcPins
  /\ \A x \in Writers : w[x].ph \in {"idle", "begun"}      \* no commit pending
  /\ gn' = gn + 1 /\ gpin' = clock /\ ehome' = home /\ erec' = rec
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, rec, ulog, rlog, hist, sch, dch, w,
                 pin, flags>>

GcUnpin ==
  /\ phase = "up" /\ gpin # NOPIN
  /\ gpin' = NOPIN
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, sch, dch,
                 w, pin, ehome, erec, flags>>

GcRead(o) ==
  /\ phase = "up" /\ gpin # NOPIN
  /\ gcBad' = (gcBad \/ Marker(o, gpin) # AsOf(o, gpin))
  /\ wMarkerUninst' = (wMarkerUninst \/ (sch[o] # <<>> /\ Vis(sch[o], gpin) # 0
                                         /\ Uninst(sch[o][Vis(sch[o], gpin)])))
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, sch, dch,
                 w, pin, gpin, ehome, erec, snapBad, certBad, recBad, instBad, wUninstRead,
                 wPartial, wOopOverUninst, wReplay, wReplaySkip, wConflictUninst>>

\* ------------------------------------------------------------ install / retention
\* install_images: candidates are the committed uninstalled images above the
\* newest InHome entry (pending or committed); the target is the newest one
\* with stamp <= min(store pins); the home write and the flip are one step, and
\* every entry older than the target (older images: superseded) goes.
Candidates(ch) ==
  LET ih == LET idx == {i \in 1..Len(ch) : ch[i].b = HB}
            IN IF idx = {} THEN 0 ELSE MinS(idx)
  IN IF ih = 0 /\ ~BugInstallAfterOop THEN {}
     ELSE {i \in 1..Len(ch) : Uninst(ch[i]) /\ (BugInstallAfterOop \/ i < ih)}
Target(ch) == LET el == {i \in Candidates(ch) : ch[i].st <= HorizonOf(StorePins)}
              IN IF el = {} THEN 0 ELSE MinS(el)

Install(o) ==
  /\ phase = "up"
  /\ Target(sch[o]) # 0
  /\ LET ch == sch[o]
         t == Target(ch)
     IN /\ home' = [home EXCEPT ![o] = ch[t].b]
        /\ ehome' = IF erec[o] = rec[o] THEN [ehome EXCEPT ![o] = ch[t].b] ELSE ehome
        /\ sch' = [sch EXCEPT ![o] = SubSeq(ch, 1, t - 1) \o <<SE(ch[t].st, HB, FALSE)>>]
        /\ rlog' = [rlog EXCEPT ![o] = SelectSeq(@, LAMBDA e : e.st > ch[t].st)]
        /\ instBad' = (instBad \/ (AllPins # {} /\ ch[t].st > MinS(AllPins)))
        /\ wPartial' = (wPartial \/ ((\E i \in 1..(t - 1) : Uninst(ch[i]))
                                     /\ (\E j \in (t + 1)..Len(ch) : Uninst(ch[j]))))
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, rec, ulog, hist, dch, w, pin, gpin,
                 erec, snapBad, certBad, recBad, gcBad, wUninstRead, wOopOverUninst, wReplay,
                 wReplaySkip, wMarkerUninst, wConflictUninst>>

\* Retention below the newest committed InHome entry (frozen copies and the
\* images an out-of-place publication made dead): prune_pre_images' rule.
PruneBelow(o) ==
  /\ phase = "up"
  /\ LET ch == sch[o]
         i == HIdx(ch)
         nch == SubSeq(ch, 1, i - 1) \o PruneR(SubSeq(ch, i, Len(ch)), HorizonOf(AllPins), FALSE)
     IN /\ i # 0 /\ nch # ch
        /\ sch' = [sch EXCEPT ![o] = nch]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, dch, w,
                 pin, gpin, ehome, erec, flags>>

DPrune(o) ==
  /\ phase = "up"
  /\ PruneR(dch[o], SnapHorizon, FALSE) # dch[o]
  /\ dch' = [dch EXCEPT ![o] = PruneR(@, SnapHorizon, FALSE)]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, sch, w,
                 pin, gpin, ehome, erec, flags>>

Release(o) ==
  /\ phase = "up"
  /\ Len(sch[o]) = 1 /\ sch[o][1].b = HB /\ sch[o][1].st # PEND
  \* BugUnlimitedRelease: step 5's drain_after_unpin_with releases every
  \* collapsed chain (release_collapsed_chains), with no MVCC condition
  /\ BugUnlimitedRelease \/ (sch[o][1].st <= SnapHorizon /\ dch[o] = <<>>)
  /\ sch' = [sch EXCEPT ![o] = <<>>]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, gn, home, rec, ulog, rlog, hist, dch, w,
                 pin, gpin, ehome, erec, flags>>

\* Full rebase: no snapshot, no pending commit (an E pin may be held).
Rebase ==
  /\ phase = "up" /\ rb < MaxRebases
  /\ \A x \in Writers : w[x].ph = "idle"
  /\ \A r \in Readers : pin[r] = NOPIN
  /\ rb' = rb + 1
  /\ base' = clock
  /\ dch' = [o \in Objs |-> <<>>]
  /\ UNCHANGED <<clock, phase, nid, nb, ab, cr, gn, home, rec, ulog, rlog, hist, sch, w, pin, gpin,
                 ehome, erec, flags>>

\* ------------------------------------------------------------ crash / recovery
Crash ==
  /\ phase = "up" /\ cr < MaxCrashes
  /\ cr' = cr + 1 /\ phase' = "down"
  /\ sch' = [o \in Objs |-> <<>>]
  /\ dch' = [o \in Objs |-> <<>>]
  /\ w' = [x \in Writers |-> IdleW]
  /\ pin' = [r \in Readers |-> NOPIN]
  /\ gpin' = NOPIN
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, gn, home, rec, ulog, rlog, hist, ehome, erec, flags>>

\* Redo recovery: undo an unpublished out-of-place record, then replay the
\* newest committed image of the object's current record.
Restored(o) == IF ulog[o] # NOVAL THEN ulog[o] ELSE home[o]
Replayable(o) == {i \in 1..Len(rlog[o]) : BugReplayIgnoresRecord \/ rlog[o][i].r = rec[o]}
Replayed(o) ==
  IF Replayable(o) = {} THEN Restored(o)
  ELSE rlog[o][IF BugReplayOldest THEN MinS(Replayable(o)) ELSE MaxS(Replayable(o))].v

Recover ==
  /\ phase = "down"
  /\ phase' = "up"
  /\ home' = [o \in Objs |-> Replayed(o)]
  /\ ulog' = [o \in Objs |-> NOVAL]
  /\ rlog' = [o \in Objs |-> <<>>]
  /\ base' = clock
  /\ recBad' = (recBad \/ \E o \in Objs : Replayed(o) # LastV(o))
  /\ wReplay' = (wReplay \/ \E o \in Objs : Replayable(o) # {})
  /\ wReplaySkip' = (wReplaySkip \/ \E o \in Objs : rlog[o] # <<>> /\ Replayable(o) = {})
  /\ UNCHANGED <<clock, nid, nb, ab, cr, rb, gn, rec, hist, sch, dch, w, pin, gpin, ehome, erec,
                 snapBad, certBad, instBad, gcBad, wUninstRead, wPartial, wOopOverUninst,
                 wMarkerUninst, wConflictUninst>>

Next ==
  \/ \E x \in Writers : WBegin(x) \/ WEnd(x) \/ Write(x) \/ Commit(x) \/ Abort(x)
  \/ \E x \in Writers, o \in Objs : CertFail(x, o) \/ \E k \in {"inplace", "oop", "create"} : Prepare(x, o, k)
  \/ \E r \in Readers : RBegin(r) \/ REnd(r)
  \/ \E r \in Readers, o \in Objs : Read(r, o)
  \/ \E o \in Objs : Install(o) \/ PruneBelow(o) \/ DPrune(o) \/ Release(o) \/ GcRead(o)
  \/ GcPin \/ GcUnpin \/ Rebase \/ Crash \/ Recover

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ properties
Stamps == 0..MaxCommits
TypeOK ==
  /\ clock \in Stamps /\ base \in Stamps /\ phase \in {"up", "down"}
  /\ gpin \in Stamps \cup {NOPIN}
  /\ \A o \in Objs :
       /\ home[o] \in 0..MaxValues \cup {NONE}
       /\ \A i \in 1..Len(sch[o]) : /\ sch[o][i].st \in Stamps \cup {PEND}
                                    /\ sch[o][i].b \in 0..MaxValues \cup {HB, NONE}
       /\ \A i \in 1..Len(dch[o]) : dch[o][i].st \in Stamps \cup {PEND}
  /\ \A x \in Writers : w[x].ph \in {"idle", "begun", "prepared", "written"}

Future == SnapPins \cup {clock}

SnapshotReadsCorrect == ~snapBad              \* R6b-1
CertificationSound   == ~certBad              \* R6b-4
InstallsRespectPins  == ~instBad              \* R6b-3
GcMarkerReadsCorrect == ~gcBad                \* R6b-6
RecoveryCommitted    == ~recBad               \* R6b-7

\* R6b-2: an InHome entry a live or future snapshot is sent to describes the
\* current record (no older image over an out-of-place record).
InHomeEntryMatchesHome ==
  phase = "up" => \A o \in Objs, p \in Future : Sel(o, p).k = "home" => home[o] = AsOf(o, p)

\* R6b-1/R6b-5: every live (and future) snapshot is still answered correctly,
\* and certification of every active writer still sees every conflict.
NothingNeededReleased ==
  phase = "up" =>
    /\ \A o \in Objs, p \in Future : Sel(o, p).v = AsOf(o, p)
    /\ \A x \in Writers, o \in Objs :
         (w[x].ph = "begun" /\ LastSt(o) > w[x].s) => Latest(o) > w[x].s

\* ------------------------------------------------------------ witnesses
NoUninstalledRead == ~wUninstRead
NoPartialInstall  == ~wPartial
NoOopOverUninst   == ~wOopOverUninst
NoReplay          == ~wReplay
NoReplaySkip      == ~wReplaySkip
NoMarkerUninst    == ~wMarkerUninst
NoConflictUninst  == ~wConflictUninst
=============================================================================
