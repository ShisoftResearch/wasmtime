------------------------------ MODULE InPlaceMvcc ------------------------------
(* Undo + MVCC: an in-place object has two version sources, the home version
   store chain (pre-images, the InHome head) and the MVCC domains chain (its
   out-of-place versions: creation, and every version a commit publishes as a
   new record).  See README.md, section "Two sources (Undo + MVCC)".

   Stamps are commit ordinals 1..MaxCommits (0 is the initial baseline).
   Values are unique writer ids; NONE is "the object does not exist".
   `home[o]` is the object's current record: the in-place home, or the new
   record an out-of-place publication made current.  One object per
   transaction; writers of one object are serialised by its write lock from
   prepare to the end of the commit (lock-based certification policies). *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Objs, InitObjs, Writers, Readers,
          MaxCommits, MaxAborts, MaxCrashes, MaxRebases, MaxBegins,
          BugNoFreeze, BugDomainsWinTie, BugBaselineZero, BugCertStoreOnly,
          BugReleaseWithDomains, BugReleaseAboveHorizon,
          FixRebaseAdopt, FixRegisterOop, FixDomainBaseline

ASSUME InitObjs \subseteq Objs

NONE  == 90    \* no version / object absent
NOVAL == 91    \* no undo image logged
HB    == 92    \* store body InHome: "the current record holds this version"
ERR   == 93    \* GC marker: NotVisible (the marker bails)
NOPIN == 99
PEND  == 100   \* stamp of a pending entry (greater than every snapshot)
MaxValues == MaxCommits + MaxAborts

VARIABLES clock, base, phase, nid, nb, ab, cr, rb,
          home, ulog, hist,          \* durable (hist is the ground truth)
          sch, dch,                  \* RAM: store chains, domains chains
          w, pin,                    \* writers, snapshot readers
          snapBad, certBad, recBad,
          wDomRead, wFrozenRead, wDomConflict, wRollback

vars == <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, dch, w, pin,
          snapBad, certBad, recBad, wDomRead, wFrozenRead, wDomConflict, wRollback>>

flags == <<snapBad, certBad, recBad, wDomRead, wFrozenRead, wDomConflict, wRollback>>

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
\* Index of the newest entry with stamp <= s (pending entries never qualify).
Vis(ch, s) == LET idx == {i \in 1..Len(ch) : ch[i].st <= s}
              IN IF idx = {} THEN 0 ELSE MinS(idx)
NewestSt(ch) == IF Vis(ch, PEND - 1) = 0 THEN 0 ELSE ch[Vis(ch, PEND - 1)].st
SN(o) == NewestSt(sch[o])            \* latest_committed_stamp (store)
DN(o) == NewestSt(dch[o])            \* newest_committed_timestamp (domains)

\* latest_committed_timestamp(Object): max over both sources and the baseline.
Latest(o) == IF BugCertStoreOnly THEN Max(base, SN(o)) ELSE Max(base, Max(DN(o), SN(o)))

\* prune_for_horizon / prune_pre_images: keep pending, every stamp > h, and the
\* newest committed entry <= h.
RECURSIVE PruneR(_, _, _)
PruneR(ch, h, kept) ==
  IF ch = <<>> THEN <<>>
  ELSE IF Head(ch).st > h THEN <<Head(ch)>> \o PruneR(Tail(ch), h, kept)
  ELSE IF ~kept THEN <<Head(ch)>> \o PruneR(Tail(ch), h, TRUE)
  ELSE PruneR(Tail(ch), h, kept)
Prune(ch, h) == PruneR(ch, h, FALSE)

Stamp(ch, t) == [i \in 1..Len(ch) |-> IF ch[i].st = PEND THEN [ch[i] EXCEPT !.st = t] ELSE ch[i]]

SE(st, b, fz) == [st |-> st, b |-> b, fz |-> fz]

\* ------------------------------------------------------------ pins
Active(x) == w[x].ph # "idle"
Pins == {pin[r] : r \in {q \in Readers : pin[q] # NOPIN}} \cup {w[x].s : x \in {y \in Writers : Active(y)}}
\* coordinator horizon_value(): oldest active snapshot, else the visible timestamp
Horizon == IF Pins = {} THEN clock ELSE MinS(Pins)

Locked(o) == \E y \in Writers : w[y].ph \in {"prepared", "written"} /\ w[y].o = o

\* ------------------------------------------------------------ the read rule
\* InPlaceStore::select + read_object_request, under the domains lock.
Sel(o, s) ==
  LET si == Vis(sch[o], s)
      di == Vis(dch[o], s)
      dv == IF di = 0 THEN NONE ELSE dch[o][di].v
  IN IF sch[o] = <<>>
     THEN [k |-> "unowned", v |-> IF dch[o] # <<>> THEN dv ELSE home[o]]
     ELSE IF si = 0
     THEN [k |-> IF di # 0 THEN "domains" ELSE "missing", v |-> dv]
     ELSE IF di # 0 /\ (\/ dch[o][di].st > sch[o][si].st
                        \/ BugDomainsWinTie /\ dch[o][di].st = sch[o][si].st)
     THEN [k |-> "domains", v |-> dv]
     ELSE IF sch[o][si].b = HB
     THEN [k |-> "home", v |-> home[o]]
     ELSE [k |-> IF sch[o][si].fz THEN "frozen" ELSE "bytes", v |-> sch[o][si].b]

\* The GC marker's E read (HomeVersionStore::read_bytes): the store only.
StoreOnly(o, s) ==
  IF sch[o] = <<>> THEN home[o]
  ELSE LET si == Vis(sch[o], s)
       IN IF si = 0 THEN ERR
          ELSE IF sch[o][si].b = HB THEN home[o] ELSE sch[o][si].b

\* ------------------------------------------------------------ init
Init ==
  /\ clock = 0 /\ base = 0 /\ phase = "up" /\ nid = 0 /\ nb = 0 /\ ab = 0 /\ cr = 0 /\ rb = 0
  /\ home = [o \in Objs |-> IF o \in InitObjs THEN 0 ELSE NONE]
  /\ ulog = [o \in Objs |-> NOVAL]
  /\ hist = [o \in Objs |-> IF o \in InitObjs THEN <<[st |-> 0, v |-> 0]>> ELSE <<>>]
  /\ sch = [o \in Objs |-> <<>>]
  /\ dch = [o \in Objs |-> <<>>]
  /\ w = [x \in Writers |-> IdleW]
  /\ pin = [r \in Readers |-> NOPIN]
  /\ snapBad = FALSE /\ certBad = FALSE /\ recBad = FALSE
  /\ wDomRead = FALSE /\ wFrozenRead = FALSE /\ wDomConflict = FALSE /\ wRollback = FALSE

\* ------------------------------------------------------------ registration rules
\* register_pre_image_at: predecessor = max(domains newest, store newest, baseline).
Pred(o) == IF BugBaselineZero THEN 0 ELSE Max(base, Max(DN(o), SN(o)))

\* The head of an existing chain is committed (the object's write lock).
RegisterPre(o, before, pred, fz) ==
  LET ch == sch[o] IN
  IF ch = <<>> THEN <<SE(PEND, HB, FALSE), SE(pred, before, FALSE)>>
  ELSE IF ch[1].b = HB
       THEN <<SE(PEND, HB, FALSE), SE(ch[1].st, before, fz)>> \o Tail(ch)       \* InHome
       ELSE IF ch[1].st >= pred
            THEN <<SE(PEND, HB, FALSE)>> \o ch                                  \* FrozenCurrent
            ELSE <<SE(PEND, HB, FALSE), SE(pred, before, FALSE)>> \o ch          \* FrozenStale

\* freeze_head: a committed InHome head becomes Bytes(current record).
Freeze(o) ==
  IF sch[o] # <<>> /\ sch[o][1].b = HB
  THEN <<SE(sch[o][1].st, home[o], TRUE)>> \o Tail(sch[o])
  ELSE sch[o]

\* prepare_object: a new chain gets a baseline entry (coordinator baseline,
\* current record) unless the object does not exist yet (new_pending).
\* FixDomainBaseline (suggested fix): stamp it max(baseline, store newest), the
\* domains' mirror of the store's baseline stamp rule.
DomBaseSt(o) == IF FixDomainBaseline THEN Max(base, SN(o)) ELSE base
DomPush(o, v, k) ==
  IF dch[o] = <<>>
  THEN IF k = "create" THEN <<[st |-> PEND, v |-> v]>>
       ELSE <<[st |-> PEND, v |-> v], [st |-> DomBaseSt(o), v |-> home[o]]>>
  ELSE <<[st |-> PEND, v |-> v]>> \o dch[o]

\* ------------------------------------------------------------ writers
WBegin(x) ==
  /\ phase = "up" /\ w[x].ph = "idle" /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ w' = [w EXCEPT ![x] = [IdleW EXCEPT !.ph = "begun", !.s = clock]]
  /\ UNCHANGED <<clock, base, phase, nid, ab, cr, rb, home, ulog, hist, sch, dch, pin, flags>>

WEnd(x) ==   \* read-only or abandoned before writing anything
  /\ phase = "up" /\ w[x].ph = "begun"
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, dch, pin, flags>>

\* First-committer-wins certification fails (under the domains lock).
CertFail(x, o) ==
  /\ phase = "up" /\ w[x].ph = "begun" /\ ~Locked(o) /\ hist[o] # <<>>
  /\ Latest(o) > w[x].s
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ wDomConflict' = (wDomConflict \/ Max(base, SN(o)) <= w[x].s)
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, dch, pin,
                 snapBad, certBad, recBad, wDomRead, wFrozenRead, wRollback>>

\* Certification passes; MvccPrepareGuard appends the domains versions and
\* register_in_place_homes freezes / registers, all under one domains lock.
Prepare(x, o, k) ==
  /\ phase = "up" /\ w[x].ph = "begun" /\ ~Locked(o) /\ nid < MaxValues
  /\ IF k = "create" THEN hist[o] = <<>> /\ home[o] = NONE /\ dch[o] = <<>> /\ sch[o] = <<>>
     ELSE hist[o] # <<>> /\ Latest(o) <= w[x].s
  /\ certBad' = (certBad \/ (k # "create" /\ LastSt(o) > w[x].s))
  /\ nid' = nid + 1
  /\ w' = [w EXCEPT ![x] = [ph |-> "prepared", o |-> o, k |-> k, s |-> w[x].s, v |-> nid + 1]]
  /\ CASE k = "inplace" ->
            /\ sch' = [sch EXCEPT ![o] = RegisterPre(o, home[o], Pred(o), FALSE)]
            /\ UNCHANGED dch
       [] k = "oop" ->
            /\ sch' = [sch EXCEPT ![o] =
                 IF FixRegisterOop THEN IF sch[o] = <<>> THEN <<>>
                                        ELSE RegisterPre(o, home[o], Pred(o), TRUE)
                 ELSE IF BugNoFreeze THEN sch[o] ELSE Freeze(o)]
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
       [] k = "create" ->
            /\ dch' = [dch EXCEPT ![o] = DomPush(o, nid + 1, k)]
            /\ UNCHANGED sch
  /\ UNCHANGED <<clock, base, phase, nb, ab, cr, rb, home, ulog, hist, pin,
                 snapBad, recBad, wDomRead, wFrozenRead, wDomConflict, wRollback>>

\* Before the commit point: durable undo image (in place) or the new record
\* (out of place; the undo image here abstracts the object-table mapping,
\* which only the commit point makes durable), then the current record changes.
Write(x) ==
  /\ phase = "up" /\ w[x].ph = "prepared"
  /\ ulog' = [ulog EXCEPT ![w[x].o] = home[w[x].o]]
  /\ home' = [home EXCEPT ![w[x].o] = w[x].v]
  /\ w' = [w EXCEPT ![x].ph = "written"]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, hist, sch, dch, pin, flags>>

\* Commit point: one commit record, shared by the store entry and the domains
\* version, is stamped (both become visible atomically).
Commit(x) ==
  /\ phase = "up" /\ w[x].ph = "written" /\ clock < MaxCommits
  /\ LET o == w[x].o IN
     /\ clock' = clock + 1
     /\ hist' = [hist EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> w[x].v])]
     /\ sch' = [sch EXCEPT ![o] = Stamp(@, clock + 1)]
     /\ dch' = [dch EXCEPT ![o] = Stamp(@, clock + 1)]
     /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<base, phase, nid, nb, ab, cr, rb, home, pin, flags>>

\* abort_pre_image_locked: remove the pending head, flip a Bytes head to InHome.
FlipBack(ch) ==
  IF ch # <<>> /\ ch[1].b # HB THEN <<SE(ch[1].st, HB, FALSE)>> \o Tail(ch) ELSE ch

\* Rollback before the commit point: restore the current record, flip the
\* store entry back, then remove the domains' pending version (frozen heads
\* stay frozen).
Abort(x) ==
  /\ phase = "up" /\ w[x].ph \in {"prepared", "written"} /\ ab < MaxAborts
  /\ ab' = ab + 1
  /\ LET o == w[x].o IN
     /\ IF w[x].ph = "written"
        THEN /\ home' = [home EXCEPT ![o] = ulog[o]]
             /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
        ELSE UNCHANGED <<home, ulog>>
     /\ sch' = [sch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN FlipBack(Tail(@)) ELSE @]
     /\ dch' = [dch EXCEPT ![o] = IF @ # <<>> /\ @[1].st = PEND THEN Tail(@) ELSE @]
  /\ w' = [w EXCEPT ![x] = IdleW]
  /\ UNCHANGED <<clock, base, phase, nid, nb, cr, rb, hist, pin, flags>>

\* ------------------------------------------------------------ readers
RBegin(r) ==
  /\ phase = "up" /\ pin[r] = NOPIN /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ pin' = [pin EXCEPT ![r] = clock]
  /\ UNCHANGED <<clock, base, phase, nid, ab, cr, rb, home, ulog, hist, sch, dch, w, flags>>

REnd(r) ==
  /\ phase = "up" /\ pin[r] # NOPIN
  /\ pin' = [pin EXCEPT ![r] = NOPIN]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, dch, w, flags>>

Read(r, o) ==
  /\ phase = "up" /\ pin[r] # NOPIN
  /\ LET s == Sel(o, pin[r]) IN
     /\ snapBad' = (snapBad \/ s.v # AsOf(o, pin[r]))
     /\ wDomRead' = (wDomRead \/ (s.k = "domains" /\ sch[o] # <<>>))
     /\ wFrozenRead' = (wFrozenRead \/ (s.k = "frozen" /\ pin[r] < LastSt(o)))
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, dch, w, pin,
                 certBad, recBad, wDomConflict, wRollback>>

\* ------------------------------------------------------------ retention
Advance(o) ==            \* advance_object / advance_all: drop unneeded pre-images
  /\ phase = "up"
  /\ Prune(sch[o], Horizon) # sch[o]
  /\ sch' = [sch EXCEPT ![o] = Prune(@, Horizon)]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, dch, w, pin, flags>>

DPrune(o) ==             \* prune_versions (never empties a committed chain)
  /\ phase = "up"
  /\ Prune(dch[o], Horizon) # dch[o]
  /\ dch' = [dch EXCEPT ![o] = Prune(@, Horizon)]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, sch, w, pin, flags>>

\* release_collapsed_in_place_chains: a chain collapsed to one committed InHome
\* entry goes when its stamp <= horizon and the domains hold no chain.
Release(o) ==
  /\ phase = "up"
  /\ Len(sch[o]) = 1 /\ sch[o][1].b = HB /\ sch[o][1].st # PEND
  /\ BugReleaseAboveHorizon \/ sch[o][1].st <= Horizon
  /\ BugReleaseWithDomains \/ dch[o] = <<>>
  /\ sch' = [sch EXCEPT ![o] = <<>>]
  /\ UNCHANGED <<clock, base, phase, nid, nb, ab, cr, rb, home, ulog, hist, dch, w, pin, flags>>

\* Full rebase (GC barrier: no snapshot, no pending commit): the domains are
\* cleared and the baseline moves to the visible timestamp.  The drain that
\* follows is Advance + Release with no pin.
\* FixRebaseAdopt (suggested fix, alternative 1): before clearing, a store chain
\* whose head is older than the domains' newest version adopts that version as
\* its InHome head (the current record holds it).
Rebase ==
  /\ phase = "up" /\ rb < MaxRebases
  /\ \A x \in Writers : w[x].ph = "idle"
  /\ \A r \in Readers : pin[r] = NOPIN
  /\ rb' = rb + 1
  /\ base' = clock
  /\ dch' = [o \in Objs |-> <<>>]
  /\ sch' = [o \in Objs |-> IF FixRebaseAdopt /\ sch[o] # <<>> /\ DN(o) > SN(o)
                            THEN <<SE(DN(o), HB, FALSE)>> \o sch[o] ELSE sch[o]]
  /\ UNCHANGED <<clock, phase, nid, nb, ab, cr, home, ulog, hist, w, pin, flags>>

\* ------------------------------------------------------------ crash / recovery
Crash ==
  /\ phase = "up" /\ cr < MaxCrashes
  /\ cr' = cr + 1 /\ phase' = "down"
  /\ sch' = [o \in Objs |-> <<>>]
  /\ dch' = [o \in Objs |-> <<>>]
  /\ w' = [x \in Writers |-> IdleW]
  /\ pin' = [r \in Readers |-> NOPIN]
  /\ UNCHANGED <<clock, base, nid, nb, ab, rb, home, ulog, hist, flags>>

\* Undo recovery rolls every uncommitted home back; the coordinator restarts
\* at the durable timestamp floor.
Recover ==
  /\ phase = "down"
  /\ phase' = "up"
  /\ home' = [o \in Objs |-> IF ulog[o] # NOVAL THEN ulog[o] ELSE home[o]]
  /\ ulog' = [o \in Objs |-> NOVAL]
  /\ base' = clock
  /\ recBad' = (recBad \/ \E o \in Objs :
                  (IF ulog[o] # NOVAL THEN ulog[o] ELSE home[o]) # LastV(o))
  /\ wRollback' = (wRollback \/ \E o \in Objs : ulog[o] # NOVAL)
  /\ UNCHANGED <<clock, nid, nb, ab, cr, rb, hist, sch, dch, w, pin,
                 snapBad, certBad, wDomRead, wFrozenRead, wDomConflict>>

Next ==
  \/ \E x \in Writers : WBegin(x) \/ WEnd(x) \/ Write(x) \/ Commit(x) \/ Abort(x)
  \/ \E x \in Writers, o \in Objs : CertFail(x, o) \/ \E k \in {"inplace", "oop", "create"} : Prepare(x, o, k)
  \/ \E r \in Readers : RBegin(r) \/ REnd(r)
  \/ \E r \in Readers, o \in Objs : Read(r, o)
  \/ \E o \in Objs : Advance(o) \/ DPrune(o) \/ Release(o)
  \/ Rebase \/ Crash \/ Recover

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ properties
Stamps == 0..MaxCommits
SEntryOK(e) == e.st \in Stamps \cup {PEND} /\ e.b \in 0..MaxValues \cup {HB} /\ e.fz \in BOOLEAN
TypeOK ==
  /\ clock \in Stamps /\ base \in Stamps /\ phase \in {"up", "down"}
  /\ \A o \in Objs :
       /\ home[o] \in 0..MaxValues \cup {NONE}
       /\ \A i \in 1..Len(sch[o]) : SEntryOK(sch[o][i])
       /\ \A i \in 1..Len(dch[o]) : dch[o][i].st \in Stamps \cup {PEND} /\ dch[o][i].v \in 0..MaxValues \cup {NONE}
  /\ \A x \in Writers : w[x].ph \in {"idle", "begun", "prepared", "written"}

Future == Pins \cup {clock}   \* every live snapshot and every snapshot that can still begin

SnapshotReadsCorrect == ~snapBad
CertificationSound   == ~certBad
RecoveryCommitted    == ~recBad

\* Whenever the read rule sends a live or future snapshot to the home (an
\* InHome entry), the home holds exactly that snapshot's version.
InHomeEntryMatchesHome ==
  phase = "up" => \A o \in Objs, p \in Future : Sel(o, p).k = "home" => home[o] = AsOf(o, p)

\* Nothing a live (or future) snapshot needs is gone: the two sources still
\* answer every such read correctly, and certification still sees every
\* conflict an active writer could have.
NothingNeededReleased ==
  phase = "up" =>
    /\ \A o \in Objs, p \in Future : Sel(o, p).v = AsOf(o, p)
    /\ \A x \in Writers, o \in Objs :
         (w[x].ph = "begun" /\ LastSt(o) > w[x].s) => Latest(o) > w[x].s

\* The GC marker's E read through the store alone (E = visible timestamp, no
\* commit pending) returns the E version.
GcMarkerReadsCorrect ==
  (phase = "up" /\ \A x \in Writers : w[x].ph \in {"idle", "begun"}) =>
    \A o \in Objs : StoreOnly(o, clock) = AsOf(o, clock)

QuiescentHome ==
  phase = "up" => \A o \in Objs : ~Locked(o) => home[o] = LastV(o)

\* ------------------------------------------------------------ witnesses
NoDomainsReadWithStore == ~wDomRead
NoFrozenOldRead        == ~wFrozenRead
NoDomainsOnlyConflict  == ~wDomConflict
NoRollback             == ~wRollback
=============================================================================
