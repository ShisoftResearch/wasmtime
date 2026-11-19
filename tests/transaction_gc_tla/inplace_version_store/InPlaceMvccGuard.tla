---------------------------- MODULE InPlaceMvccGuard ----------------------------
(* Undo + MVCC as implemented by 7d1b50d61e and ba81073f58: InPlaceMvcc.tla
   with its fixes built in (FixRegisterOop, FixDomainBaseline) and two details
   that spec abstracts made explicit.  See README.md, "Relocation and the
   marker fallback guard".

   - Records.  Each object has records 0..MaxRecs with contents `mem[o][r]`;
     `cur[o]` is the record the object table maps (its current record) and
     `loc[o]` the record the store chain stands for (`ObjChain::home`).  An
     out-of-place publication writes a fresh record before the commit point;
     after the commit point the publication is installed (cur moves), then
     `relocate_home` moves `loc`, then the commit record is stamped.
   - GC E pin.  Taken with no commit pending (E = clock, the E inventory is
     `erec`), held while commits continue.  The marker's E read is
     `read_e_through_store`: the store at E, `NoChain` reading the E record,
     and on `NotVisible` the E record only if it is not the chain's record
     (`home_location`), else the cycle fails.
   - Crash and recovery are left out (covered by InPlaceMvcc.tla). *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Objs, InitObjs, Writers, Readers,
          MaxCommits, MaxAborts, MaxRebases, MaxBegins, MaxGcPins, MaxRecs,
          RebaseMode,   \* "code": rebase ignores the E pin; "forbid": the step-7 rule;
                        \* "clamp": rebase keeps the baseline at or below a held E pin
          BugFallbackUnguarded, BugRelocateEarly, BugStampBeforeRelocate

ASSUME InitObjs \subseteq Objs /\ RebaseMode \in {"code", "forbid", "clamp"}

NONE  == 90
NOVAL == 91
HB    == 92
FAIL  == 93    \* the marker fails the cycle
NOPIN == 99
PEND  == 100
MaxValues == MaxCommits + MaxAborts

VARIABLES clock, base, nid, nb, ab, rb, gn,
          mem, cur, nxt, ulog, hist,
          sch, dch, loc,
          w, pin, gpin, erec,
          snapBad, certBad, gcBad, gcFail,
          wFallback, wWindow, wRelocated

vars == <<clock, base, nid, nb, ab, rb, gn, mem, cur, nxt, ulog, hist, sch, dch, loc, w, pin,
          gpin, erec, snapBad, certBad, gcBad, gcFail, wFallback, wWindow, wRelocated>>
flags == <<snapBad, certBad, gcBad, gcFail, wFallback, wWindow, wRelocated>>
gcvars == <<gn, gpin, erec>>

IdleW == [ph |-> "idle", o |-> CHOOSE o \in Objs : TRUE, k |-> "none", s |-> 0, v |-> 0, nr |-> 0]

Max(a, b) == IF a >= b THEN a ELSE b
MinS(S) == CHOOSE x \in S : \A y \in S : x <= y
MaxS(S) == CHOOSE x \in S : \A y \in S : y <= x

AsOf(o, s) == LET idx == {i \in 1..Len(hist[o]) : hist[o][i].st <= s}
              IN IF idx = {} THEN NONE ELSE hist[o][MaxS(idx)].v
LastSt(o) == IF hist[o] = <<>> THEN 0 ELSE hist[o][Len(hist[o])].st

Vis(ch, s) == LET idx == {i \in 1..Len(ch) : ch[i].st <= s}
              IN IF idx = {} THEN 0 ELSE MinS(idx)
NewestSt(ch) == IF Vis(ch, PEND - 1) = 0 THEN 0 ELSE ch[Vis(ch, PEND - 1)].st
SN(o) == NewestSt(sch[o])
DN(o) == NewestSt(dch[o])
Latest(o) == Max(base, Max(DN(o), SN(o)))
HIdx(ch) == LET idx == {i \in 1..Len(ch) : ch[i].b = HB /\ ch[i].st # PEND}
            IN IF idx = {} THEN 0 ELSE MinS(idx)

RECURSIVE PruneR(_, _, _)
PruneR(ch, h, kept) ==
  IF ch = <<>> THEN <<>>
  ELSE IF Head(ch).st > h THEN <<Head(ch)>> \o PruneR(Tail(ch), h, kept)
  ELSE IF ~kept THEN <<Head(ch)>> \o PruneR(Tail(ch), h, TRUE)
  ELSE PruneR(Tail(ch), h, kept)
Stamp(ch, t) == [i \in 1..Len(ch) |-> IF ch[i].st = PEND THEN [ch[i] EXCEPT !.st = t] ELSE ch[i]]
SE(st, b) == [st |-> st, b |-> b]

Active(x) == w[x].ph # "idle"
SnapPins == {pin[r] : r \in {q \in Readers : pin[q] # NOPIN}} \cup {w[x].s : x \in {y \in Writers : Active(y)}}
GPins == IF gpin = NOPIN THEN {} ELSE {gpin}
HorizonOf(S) == IF S = {} THEN clock ELSE MinS(S)
Pending == {x \in Writers : w[x].ph \notin {"idle", "begun"}}
Locked(o) == \E y \in Pending : w[y].o = o

Home(o) == mem[o][cur[o]]

\* ------------------------------------------------------------ reads
Sel(o, s) ==
  LET si == Vis(sch[o], s)
      di == Vis(dch[o], s)
      dv == IF di = 0 THEN NONE ELSE dch[o][di].v
  IN IF sch[o] = <<>>
     THEN [k |-> "unowned", v |-> IF dch[o] # <<>> THEN dv ELSE Home(o)]
     ELSE IF si = 0 THEN [k |-> "domains", v |-> dv]
     ELSE IF di # 0 /\ dch[o][di].st > sch[o][si].st THEN [k |-> "domains", v |-> dv]
     ELSE IF sch[o][si].b = HB THEN [k |-> "home", v |-> Home(o)]
     ELSE [k |-> "bytes", v |-> sch[o][si].b]

\* read_e_through_store at E = gpin
Marker(o) ==
  IF sch[o] = <<>> THEN mem[o][erec[o]]
  ELSE LET si == Vis(sch[o], gpin)
       IN IF si = 0
          THEN IF BugFallbackUnguarded \/ erec[o] # loc[o] THEN mem[o][erec[o]] ELSE FAIL
          ELSE IF sch[o][si].b = HB THEN mem[o][loc[o]] ELSE sch[o][si].b

\* an out-of-place publication between install and stamp (cur moved, head pending)
InWindow(o) == \E x \in Writers : w[x].o = o /\ w[x].k = "oop" /\ w[x].ph \in {"installed", "relocated"}

\* ------------------------------------------------------------ init
Init ==
  /\ clock = 0 /\ base = 0 /\ nid = 0 /\ nb = 0 /\ ab = 0 /\ rb = 0 /\ gn = 0
  /\ mem = [o \in Objs |-> [r \in 0..MaxRecs |-> IF o \in InitObjs /\ r = 0 THEN 0 ELSE NONE]]
  /\ cur = [o \in Objs |-> 0]
  /\ nxt = [o \in Objs |-> 1]      \* record 0 is the initial record (NONE if absent)
  /\ ulog = [o \in Objs |-> NOVAL]
  /\ hist = [o \in Objs |-> IF o \in InitObjs THEN <<[st |-> 0, v |-> 0]>> ELSE <<>>]
  /\ sch = [o \in Objs |-> <<>>]
  /\ dch = [o \in Objs |-> <<>>]
  /\ loc = [o \in Objs |-> 0]
  /\ w = [x \in Writers |-> IdleW]
  /\ pin = [r \in Readers |-> NOPIN]
  /\ gpin = NOPIN /\ erec = cur
  /\ snapBad = FALSE /\ certBad = FALSE /\ gcBad = FALSE /\ gcFail = FALSE
  /\ wFallback = FALSE /\ wWindow = FALSE /\ wRelocated = FALSE

\* ------------------------------------------------------------ registration (as implemented)
Pred(o) == Max(base, Max(DN(o), SN(o)))
\* register_pre_image_at (in place, and out of place with before = current record)
RegisterPre(o) ==
  LET ch == sch[o] IN
  IF ch = <<>> THEN <<SE(PEND, HB), SE(Pred(o), Home(o))>>
  ELSE IF ch[1].b = HB THEN <<SE(PEND, HB), SE(ch[1].st, Home(o))>> \o Tail(ch)
  ELSE IF ch[1].st >= Pred(o) THEN <<SE(PEND, HB)>> \o ch
  ELSE <<SE(PEND, HB), SE(Pred(o), Home(o))>> \o ch
DomPush(o, v, k) ==
  IF dch[o] = <<>>
  THEN IF k = "create" THEN <<[st |-> PEND, v |-> v]>>
       ELSE <<[st |-> PEND, v |-> v], [st |-> Max(base, SN(o)), v |-> Home(o)]>>
  ELSE <<[st |-> PEND, v |-> v]>> \o dch[o]
FlipBack(ch) == IF ch # <<>> /\ ch[1].b # HB THEN <<SE(ch[1].st, HB)>> \o Tail(ch) ELSE ch

\* ------------------------------------------------------------ writers

WBegin(x) ==
  /\ w[x].ph = "idle" /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ w' = [w EXCEPT ![x] = [IdleW EXCEPT !.ph = "begun", !.s = clock]]
  /\ UNCHANGED <<clock, base, nid, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, pin, gcvars, flags>>

WEnd(x) ==
  /\ w[x].ph = "begun"
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, pin, gcvars, flags>>

CertFail(x, o) ==
  /\ w[x].ph = "begun" /\ ~Locked(o) /\ hist[o] # <<>> /\ Latest(o) > w[x].s
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, pin, gcvars, flags>>

Prepare(x, o, k) ==
  /\ w[x].ph = "begun" /\ ~Locked(o) /\ nid < MaxValues
  /\ IF k = "create" THEN hist[o] = <<>> /\ dch[o] = <<>> /\ sch[o] = <<>>
     ELSE hist[o] # <<>> /\ Latest(o) <= w[x].s
  /\ k # "inplace" => nxt[o] <= MaxRecs
  /\ certBad' = (certBad \/ (k # "create" /\ LastSt(o) > w[x].s))
  /\ nid' = nid + 1
  /\ w' = [w EXCEPT ![x] = [ph |-> "prepared", o |-> o, k |-> k, s |-> w[x].s, v |-> nid + 1,
                            nr |-> IF k = "inplace" THEN cur[o] ELSE nxt[o]]]
  /\ nxt' = IF k = "inplace" THEN nxt ELSE [nxt EXCEPT ![o] = @ + 1]
  /\ CASE k = "inplace" ->
            /\ sch' = [sch EXCEPT ![o] = RegisterPre(o)]
            /\ loc' = [loc EXCEPT ![o] = cur[o]]
            /\ UNCHANGED dch
       [] k = "oop" ->
            /\ IF sch[o] # <<>>
               THEN /\ sch' = [sch EXCEPT ![o] = RegisterPre(o)]
                    /\ loc' = [loc EXCEPT ![o] = cur[o]]      \* before = current record
               ELSE UNCHANGED <<sch, loc>>
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
       [] k = "create" ->
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
            /\ UNCHANGED <<sch, loc>>
  /\ UNCHANGED <<clock, base, nb, ab, rb, mem, cur, ulog, hist, pin, gcvars,
                 snapBad, gcBad, gcFail, wFallback, wWindow, wRelocated>>

\* in place: undo image, then the home write; out of place: the new record
Write(x) ==
  /\ w[x].ph = "prepared"
  /\ LET o == w[x].o IN
     /\ IF w[x].k = "inplace"
        THEN /\ ulog' = [ulog EXCEPT ![o] = mem[o][cur[o]]]
             /\ mem' = [mem EXCEPT ![o][cur[o]] = w[x].v]
        ELSE /\ mem' = [mem EXCEPT ![o][w[x].nr] = w[x].v]
             /\ UNCHANGED ulog
     /\ IF BugRelocateEarly /\ w[x].k = "oop" /\ sch[o] # <<>>
        THEN loc' = [loc EXCEPT ![o] = w[x].nr] ELSE UNCHANGED loc
  /\ w' = [w EXCEPT ![x].ph = "written"]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, cur, nxt, hist, sch, dch, pin, gcvars, flags>>

StampCommit(x) ==
  LET o == w[x].o IN
  /\ clock < MaxCommits
  /\ clock' = clock + 1
  /\ hist' = [hist EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> w[x].v])]
  /\ sch' = [sch EXCEPT ![o] = Stamp(@, clock + 1)]
  /\ dch' = [dch EXCEPT ![o] = Stamp(@, clock + 1)]
  /\ w' = [w EXCEPT ![x] = IdleW]

\* in place: commit point and stamp
CommitInPlace(x) ==
  /\ w[x].ph = "written" /\ w[x].k = "inplace"
  /\ StampCommit(x)
  /\ ulog' = [ulog EXCEPT ![w[x].o] = NOVAL]
  /\ UNCHANGED <<base, nid, nb, ab, rb, mem, cur, nxt, loc, pin, gcvars, flags>>

\* out of place / create: commit point (no abort after it) ...
CommitPoint(x) ==
  /\ w[x].ph = "written" /\ w[x].k # "inplace" /\ clock < MaxCommits
  /\ w' = [w EXCEPT ![x].ph = "committed"]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, pin, gcvars, flags>>

\* ... the publication is installed: the object table maps the new record ...
InstallPub(x) ==
  /\ w[x].ph = "committed"
  /\ cur' = [cur EXCEPT ![w[x].o] = w[x].nr]
  /\ w' = [w EXCEPT ![x].ph = "installed"]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, nxt, ulog, hist, sch, dch, loc, pin, gcvars, flags>>

\* ... relocate_home moves the chain to it (head must be this commit's) ...
Relocate(x) ==
  /\ w[x].ph = "installed"
  /\ ~BugStampBeforeRelocate
  /\ loc' = IF sch[w[x].o] # <<>> /\ sch[w[x].o][1].st = PEND
            THEN [loc EXCEPT ![w[x].o] = w[x].nr] ELSE loc
  /\ w' = [w EXCEPT ![x].ph = "relocated"]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, pin, gcvars, flags>>

\* ... and the commit record is stamped.  (BugStampBeforeRelocate: stamped
\* straight after the install, the relocation lost.)
StampOop(x) ==
  /\ IF BugStampBeforeRelocate THEN w[x].ph = "installed" ELSE w[x].ph = "relocated"
  /\ StampCommit(x)
  /\ UNCHANGED <<base, nid, nb, ab, rb, mem, cur, nxt, ulog, loc, pin, gcvars, flags>>

Abort(x) ==
  /\ w[x].ph \in {"prepared", "written"} /\ ab < MaxAborts
  /\ ab' = ab + 1
  /\ LET o == w[x].o IN
     /\ IF w[x].ph = "written" /\ w[x].k = "inplace"
        THEN /\ mem' = [mem EXCEPT ![o][cur[o]] = ulog[o]]
             /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
        ELSE UNCHANGED <<mem, ulog>>
     /\ sch' = [sch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN FlipBack(Tail(@)) ELSE @]
     /\ dch' = [dch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN Tail(@) ELSE @]
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, nid, nb, rb, cur, nxt, hist, loc, pin, gcvars, flags>>

\* ------------------------------------------------------------ readers and the marker
RBegin(r) ==
  /\ pin[r] = NOPIN /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ pin' = [pin EXCEPT ![r] = clock]
  /\ UNCHANGED <<clock, base, nid, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, w, gcvars, flags>>

REnd(r) ==
  /\ pin[r] # NOPIN
  /\ pin' = [pin EXCEPT ![r] = NOPIN]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, w, gcvars, flags>>

Read(r, o) ==
  /\ pin[r] # NOPIN
  /\ snapBad' = (snapBad \/ Sel(o, pin[r]).v # AsOf(o, pin[r]))
  /\ wWindow' = (wWindow \/ InWindow(o))
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, w, pin, gcvars,
                 certBad, gcBad, gcFail, wFallback, wRelocated>>

GcPin ==
  /\ gpin = NOPIN /\ gn < MaxGcPins /\ Pending = {}
  /\ gn' = gn + 1 /\ gpin' = clock /\ erec' = cur
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, dch, loc, w, pin, flags>>

GcUnpin ==
  /\ gpin # NOPIN
  /\ gpin' = NOPIN
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, gn, mem, cur, nxt, ulog, hist, sch, dch, loc, w, pin, erec, flags>>

\* an E inventory member: the object existed at E
GcRead(o) ==
  /\ gpin # NOPIN /\ AsOf(o, gpin) # NONE
  /\ LET m == Marker(o) IN
     /\ gcFail' = (gcFail \/ m = FAIL)
     /\ gcBad' = (gcBad \/ (m # FAIL /\ m # AsOf(o, gpin)))
     /\ wFallback' = (wFallback \/ (sch[o] # <<>> /\ Vis(sch[o], gpin) = 0 /\ m # FAIL))
     /\ wRelocated' = (wRelocated \/ (sch[o] # <<>> /\ loc[o] # erec[o]))
     /\ wWindow' = (wWindow \/ InWindow(o))
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, gn, mem, cur, nxt, ulog, hist, sch, dch, loc, w, pin,
                 gpin, erec, snapBad, certBad>>

\* ------------------------------------------------------------ retention and rebase
Advance(o) ==
  /\ PruneR(sch[o], HorizonOf(SnapPins \cup GPins), FALSE) # sch[o]
  /\ sch' = [sch EXCEPT ![o] = PruneR(@, HorizonOf(SnapPins \cup GPins), FALSE)]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, dch, loc, w, pin, gcvars, flags>>

DPrune(o) ==
  /\ PruneR(dch[o], HorizonOf(SnapPins), FALSE) # dch[o]
  /\ dch' = [dch EXCEPT ![o] = PruneR(@, HorizonOf(SnapPins), FALSE)]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, sch, loc, w, pin, gcvars, flags>>

Release(o) ==
  /\ Len(sch[o]) = 1 /\ sch[o][1].b = HB /\ sch[o][1].st # PEND
  /\ sch[o][1].st <= HorizonOf(SnapPins) /\ dch[o] = <<>>
  /\ sch' = [sch EXCEPT ![o] = <<>>]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, mem, cur, nxt, ulog, hist, dch, loc, w, pin, gcvars, flags>>

\* Full rebase (MVCC GC barrier: no snapshot, no pending commit).  The code
\* does not look at the E pin; the step-7 rule forbids a rebase while it is
\* held; "clamp" is the rejected alternative of a rebase-aware baseline.
Rebase ==
  /\ rb < MaxRebases
  /\ \A x \in Writers : w[x].ph = "idle"
  /\ \A r \in Readers : pin[r] = NOPIN
  /\ RebaseMode = "forbid" => gpin = NOPIN
  /\ rb' = rb + 1
  /\ base' = IF RebaseMode = "clamp" /\ gpin # NOPIN /\ gpin < clock THEN gpin ELSE clock
  /\ dch' = [o \in Objs |-> <<>>]
  /\ UNCHANGED <<clock, nid, nb, ab, gn, mem, cur, nxt, ulog, hist, sch, loc, w, pin, gpin, erec, flags>>

Next ==
  \/ \E x \in Writers : WBegin(x) \/ WEnd(x) \/ Write(x) \/ CommitInPlace(x) \/ CommitPoint(x)
                        \/ InstallPub(x) \/ Relocate(x) \/ StampOop(x) \/ Abort(x)
  \/ \E x \in Writers, o \in Objs : CertFail(x, o) \/ \E k \in {"inplace", "oop", "create"} : Prepare(x, o, k)
  \/ \E r \in Readers : RBegin(r) \/ REnd(r)
  \/ \E r \in Readers, o \in Objs : Read(r, o)
  \/ \E o \in Objs : Advance(o) \/ DPrune(o) \/ Release(o) \/ GcRead(o)
  \/ GcPin \/ GcUnpin \/ Rebase

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ properties
TypeOK ==
  /\ clock \in 0..MaxCommits /\ base \in 0..MaxCommits
  /\ \A o \in Objs : cur[o] \in 0..MaxRecs /\ loc[o] \in 0..MaxRecs

Future == SnapPins \cup {clock}

SnapshotReadsCorrect == ~snapBad
CertificationSound   == ~certBad
GcMarkerReadsCorrect == ~gcBad     \* a marker read that returns, returns the E version
GcMarkerNeverFails   == ~gcFail    \* the fallback guard never fails the cycle

NothingNeededReleased ==
  \A o \in Objs, p \in Future : Sel(o, p).v = AsOf(o, p)

\* Q1: a committed InHome entry (the only kind a reader or the marker follows)
\* stands for the live record; the chain's record is the live record except in
\* the window between the install and the relocation of a pending publication
\* (whose new record is durable, the commit point passed).
InHomeLocationLive ==
  \A o \in Objs : HIdx(sch[o]) # 0 => loc[o] = cur[o]
LocationSound ==
  \A o \in Objs : sch[o] # <<>> =>
    \/ loc[o] = cur[o]
    \/ \E x \in Writers : w[x].o = o /\ w[x].k = "oop" /\ w[x].ph = "installed"

\* witnesses
NoFallbackRead  == ~wFallback
NoWindowRead    == ~wWindow
NoRelocatedRead == ~wRelocated
=============================================================================
