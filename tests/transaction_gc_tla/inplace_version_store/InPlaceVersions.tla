------------------------------ MODULE InPlaceVersions ------------------------------
(* One version store for in-place object homes, Undo (pre-image retention) and
   Redo (delayed install).  See README.md.  Commit stamps are 1..MaxCommits;
   the value written by a transaction is its unique id, so value order equals
   commit order per object (writers of one object are serialised by its lock). *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Scheme, Objs, SnapReaders, GcReaders, CurReaders,
          MaxCommits, MaxAborts, MaxCrashes, MaxBegins,
          BugDropEarly, BugInstallEarly, BugReadHomeOld, BugLateRegister,
          BugFlipNonAtomic, BugRecoverOlder, BugAbortLeaves, BugIgnoreGcPin

ASSUME Scheme \in {"Undo", "Redo"}

Readers == SnapReaders \cup GcReaders \cup CurReaders
PEND == 100   \* stamp of a pending (unpublished) entry
TORN == 101   \* home bytes while a writer overwrites them
NOVAL == 102
HB == 103     \* entry body "this version is what the home holds"
NOPIN == 104

VARIABLES clock, nid, ab, cr, nb, phase,
          home, hist, ulog, rlog,            \* durable
          chain, gen, wr, wv, inst, delayed, \* RAM (lost by a crash)
          pin, act, rd,                      \* readers
          snapBad, curBad, recBad, oldFromStore, lateInstall, replayed, rolledBack

vars == <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, chain, gen, wr, wv,
          inst, delayed, pin, act, rd, snapBad, curBad, recBad, oldFromStore,
          lateInstall, replayed, rolledBack>>

IdleRd == [ph |-> "idle", o |-> CHOOSE o \in Objs : TRUE, g |-> 0, lo |-> 0, v |-> NOVAL]

\* ------------------------------------------------------------ ground truth
LastSt(o) == hist[o][Len(hist[o])].st
LastV(o)  == hist[o][Len(hist[o])].v
AsOf(o, s) == LET idx == {i \in 1..Len(hist[o]) : hist[o][i].st <= s}
              IN hist[o][CHOOSE i \in idx : \A j \in idx : j <= i]

\* ------------------------------------------------------------ the store
Vis(ch, s) == LET idx == {i \in 1..Len(ch) : ch[i].st <= s}
              IN IF idx = {} THEN 0 ELSE CHOOSE i \in idx : \A j \in idx : i <= j
HIdx(ch) == LET idx == {i \in 1..Len(ch) : ch[i].body = HB}
            IN IF idx = {} THEN 0 ELSE CHOOSE i \in idx : TRUE
NewestCommitted(ch) == LET idx == {i \in 1..Len(ch) : ch[i].st # PEND}
                       IN IF idx = {} THEN 0 ELSE CHOOSE i \in idx : \A j \in idx : i <= j
Normalize(ch) == IF Len(ch) = 1 /\ ch[1].body = HB /\ ch[1].st # PEND THEN <<>> ELSE ch

SnapPins == {pin[r] : r \in {x \in SnapReaders : pin[x] # NOPIN}}
GcPins   == {pin[r] : r \in {x \in GcReaders : pin[x] # NOPIN}}
AllPins  == SnapPins \cup GcPins
RetirePins == IF BugIgnoreGcPin THEN SnapPins ELSE AllPins

\* The single pin predicate: is the state of entry i (valid from ch[i].st up to the
\* stamp of the next newer entry) still needed?  The newest committed state is
\* always needed (current readers, abort restore); a pending newer entry counts
\* as +infinity.
Needed(ch, i) ==
   \/ i = NewestCommitted(ch)
   \/ /\ ~BugDropEarly
      /\ \E p \in RetirePins :
           /\ ch[i].st <= p
           /\ IF i = 1 THEN TRUE ELSE p < ch[i-1].st

\* ------------------------------------------------------------ init
Init ==
  /\ clock = 0 /\ nid = 0 /\ ab = 0 /\ cr = 0 /\ nb = 0 /\ phase = "up"
  /\ home = [o \in Objs |-> 0]
  /\ hist = [o \in Objs |-> <<[st |-> 0, v |-> 0]>>]
  /\ ulog = [o \in Objs |-> NOVAL]
  /\ rlog = [o \in Objs |-> <<>>]
  /\ chain = [o \in Objs |-> <<>>]
  /\ gen = [o \in Objs |-> 0]
  /\ wr = [o \in Objs |-> "idle"]
  /\ wv = [o \in Objs |-> 0]
  /\ inst = [o \in Objs |-> NOVAL]
  /\ delayed = [o \in Objs |-> FALSE]
  /\ pin = [r \in Readers |-> NOPIN]
  /\ act = [r \in Readers |-> r \in CurReaders]
  /\ rd = [r \in Readers |-> IdleRd]
  /\ snapBad = FALSE /\ curBad = FALSE /\ recBad = FALSE
  /\ oldFromStore = FALSE /\ lateInstall = FALSE /\ replayed = FALSE /\ rolledBack = FALSE

\* ------------------------------------------------------------ writers
PushUndo(o, pre) ==
  <<[st |-> PEND, body |-> HB]>> \o
    (IF chain[o] = <<>> THEN <<[st |-> LastSt(o), body |-> pre]>>
     ELSE <<[st |-> chain[o][1].st, body |-> pre]>> \o Tail(chain[o]))

Prepare(o) ==
  /\ phase = "up" /\ wr[o] = "idle" /\ inst[o] = NOVAL
  /\ nid < MaxCommits + MaxAborts
  /\ nid' = nid + 1
  /\ wv' = [wv EXCEPT ![o] = nid + 1]
  /\ IF Scheme = "Undo"
     THEN /\ ulog' = [ulog EXCEPT ![o] = home[o]]          \* durable undo image first
          /\ chain' = IF BugLateRegister THEN chain
                      ELSE [chain EXCEPT ![o] = PushUndo(o, home[o])]
          /\ gen' = IF BugLateRegister THEN gen ELSE [gen EXCEPT ![o] = @ + 1]
          /\ wr' = [wr EXCEPT ![o] = "prepared"]
     ELSE /\ chain' = [chain EXCEPT ![o] =
                  <<[st |-> PEND, body |-> nid + 1]>> \o
                    (IF chain[o] = <<>> THEN <<[st |-> LastSt(o), body |-> HB]>> ELSE chain[o])]
          /\ gen' = [gen EXCEPT ![o] = @ + 1]
          /\ wr' = [wr EXCEPT ![o] = "ready"]
          /\ UNCHANGED ulog
  /\ UNCHANGED <<clock, ab, cr, nb, phase, home, hist, rlog, inst, delayed, pin, act, rd,
                 snapBad, curBad, recBad, oldFromStore, lateInstall, replayed, rolledBack>>

HomeBegin(o) ==
  /\ phase = "up" /\ Scheme = "Undo" /\ wr[o] = "prepared"
  /\ home' = [home EXCEPT ![o] = TORN]
  /\ wr' = [wr EXCEPT ![o] = "torn"]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, hist, ulog, rlog, chain, gen, wv, inst,
                 delayed, pin, act, rd, snapBad, curBad, recBad, oldFromStore,
                 lateInstall, replayed, rolledBack>>

HomeEnd(o) ==
  /\ phase = "up" /\ Scheme = "Undo" /\ wr[o] = "torn"
  /\ home' = [home EXCEPT ![o] = wv[o]]
  /\ wr' = [wr EXCEPT ![o] = IF BugLateRegister THEN "written" ELSE "ready"]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, hist, ulog, rlog, chain, gen, wv, inst,
                 delayed, pin, act, rd, snapBad, curBad, recBad, oldFromStore,
                 lateInstall, replayed, rolledBack>>

\* Control only: entry registered after the home write.
Register(o) ==
  /\ phase = "up" /\ BugLateRegister /\ Scheme = "Undo" /\ wr[o] = "written"
  /\ chain' = [chain EXCEPT ![o] = PushUndo(o, ulog[o])]
  /\ gen' = [gen EXCEPT ![o] = @ + 1]
  /\ wr' = [wr EXCEPT ![o] = "ready"]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, wv, inst,
                 delayed, pin, act, rd, snapBad, curBad, recBad, oldFromStore,
                 lateInstall, replayed, rolledBack>>

Publish(o) ==
  /\ phase = "up" /\ wr[o] = "ready" /\ clock < MaxCommits
  /\ clock' = clock + 1
  /\ hist' = [hist EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> wv[o]])]
  /\ chain' = [chain EXCEPT ![o] = [@ EXCEPT ![1].st = clock + 1]]
  /\ wr' = [wr EXCEPT ![o] = "idle"]
  /\ IF Scheme = "Undo"
     THEN /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
          /\ UNCHANGED <<rlog, delayed>>
     ELSE /\ rlog' = [rlog EXCEPT ![o] = Append(@, [st |-> clock + 1, v |-> wv[o]])]
          /\ delayed' = [delayed EXCEPT ![o] = \E p \in RetirePins : p < clock + 1]
          /\ UNCHANGED ulog
  /\ UNCHANGED <<nid, ab, cr, nb, phase, home, gen, wv, inst, pin, act, rd,
                 snapBad, curBad, recBad, oldFromStore, lateInstall, replayed, rolledBack>>

AbortChain(o) ==
  IF chain[o] = <<>> \/ chain[o][1].st # PEND THEN chain[o]
  ELSE IF BugAbortLeaves
       THEN <<[st |-> clock, body |-> chain[o][1].body]>> \o Tail(chain[o])
       ELSE IF Scheme = "Undo"
            THEN <<[st |-> Tail(chain[o])[1].st, body |-> HB]>> \o Tail(Tail(chain[o]))
            ELSE Tail(chain[o])

Abort(o) ==
  /\ phase = "up" /\ wr[o] # "idle" /\ ab < MaxAborts
  /\ ab' = ab + 1
  /\ \* Undo: restore the home first, then flip the entry (one atomic step here;
     \* the order matters only to concurrent torn readers, covered by the seqlock)
     IF Scheme = "Undo"
     THEN /\ home' = [home EXCEPT ![o] = ulog[o]]
          /\ ulog' = [ulog EXCEPT ![o] = NOVAL]
     ELSE UNCHANGED <<home, ulog>>
  /\ chain' = [chain EXCEPT ![o] = Normalize(AbortChain(o))]
  /\ gen' = [gen EXCEPT ![o] = @ + 1]
  /\ wr' = [wr EXCEPT ![o] = "idle"]
  /\ UNCHANGED <<clock, nid, cr, nb, phase, hist, rlog, wv, inst, delayed, pin, act, rd,
                 snapBad, curBad, recBad, oldFromStore, lateInstall, replayed, rolledBack>>

\* ------------------------------------------------------------ retirement / install
Drop(o, i) ==            \* Undo: retire a pre-image no pin needs
  /\ phase = "up" /\ Scheme = "Undo"
  /\ i \in 2..Len(chain[o])
  /\ chain[o][i].body # HB /\ chain[o][i].st # PEND
  /\ ~Needed(chain[o], i)
  /\ chain' = [chain EXCEPT ![o] = Normalize(SubSeq(@, 1, i - 1) \o SubSeq(@, i + 1, Len(@)))]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, gen, wr, wv, inst,
                 delayed, pin, act, rd, snapBad, curBad, recBad, oldFromStore,
                 lateInstall, replayed, rolledBack>>

InstallOk(o) ==
  LET h == Len(chain[o]) IN
  /\ h >= 2 /\ chain[o][h].body = HB /\ chain[o][h-1].st # PEND
  /\ inst[o] = NOVAL
  /\ \/ BugInstallEarly
     \/ \A p \in RetirePins : p >= chain[o][h-1].st

\* chain after flipping the oldest uninstalled version to InHome (dropping the base)
FlippedChain(o) ==
  LET h == Len(chain[o]) IN
  Normalize(SubSeq(chain[o], 1, h - 2) \o <<[st |-> chain[o][h-1].st, body |-> HB]>>)

Install(o) ==            \* Redo: home write + chain-head flip, atomic
  /\ phase = "up" /\ Scheme = "Redo" /\ ~BugFlipNonAtomic
  /\ InstallOk(o)
  /\ LET h == Len(chain[o]) IN
     /\ home' = [home EXCEPT ![o] = chain[o][h-1].body]
     /\ rlog' = [rlog EXCEPT ![o] = SelectSeq(@, LAMBDA e : e.v > chain[o][h-1].body)]
  /\ chain' = [chain EXCEPT ![o] = FlippedChain(o)]
  /\ gen' = [gen EXCEPT ![o] = @ + 1]
  /\ lateInstall' = (lateInstall \/ delayed[o])
  /\ delayed' = [delayed EXCEPT ![o] = FALSE]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, hist, ulog, wr, wv, inst, pin, act, rd,
                 snapBad, curBad, recBad, oldFromStore, replayed, rolledBack>>

InstallFlip(o) ==        \* control: flip first ...
  /\ phase = "up" /\ Scheme = "Redo" /\ BugFlipNonAtomic
  /\ InstallOk(o)
  /\ inst' = [inst EXCEPT ![o] = chain[o][Len(chain[o]) - 1].body]
  /\ chain' = [chain EXCEPT ![o] = FlippedChain(o)]
  /\ gen' = [gen EXCEPT ![o] = @ + 1]
  /\ lateInstall' = (lateInstall \/ delayed[o])
  /\ delayed' = [delayed EXCEPT ![o] = FALSE]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, wr, wv, pin, act, rd,
                 snapBad, curBad, recBad, oldFromStore, replayed, rolledBack>>

InstallWrite(o) ==       \* ... then write the home
  /\ phase = "up" /\ Scheme = "Redo" /\ BugFlipNonAtomic /\ inst[o] # NOVAL
  /\ home' = [home EXCEPT ![o] = inst[o]]
  /\ rlog' = [rlog EXCEPT ![o] = SelectSeq(@, LAMBDA e : e.v > inst[o])]
  /\ inst' = [inst EXCEPT ![o] = NOVAL]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, hist, ulog, chain, gen, wr, wv, delayed,
                 pin, act, rd, snapBad, curBad, recBad, oldFromStore, lateInstall,
                 replayed, rolledBack>>

\* ------------------------------------------------------------ readers
Begin(r) ==
  /\ phase = "up" /\ r \notin CurReaders /\ ~act[r] /\ nb < MaxBegins
  /\ nb' = nb + 1
  /\ act' = [act EXCEPT ![r] = TRUE]
  /\ pin' = [pin EXCEPT ![r] = clock]
  /\ UNCHANGED <<clock, nid, ab, cr, phase, home, hist, ulog, rlog, chain, gen, wr, wv, inst,
                 delayed, rd, snapBad, curBad, recBad, oldFromStore, lateInstall,
                 replayed, rolledBack>>

End(r) ==
  /\ phase = "up" /\ r \notin CurReaders /\ act[r] /\ rd[r].ph = "idle"
  /\ act' = [act EXCEPT ![r] = FALSE]
  /\ pin' = [pin EXCEPT ![r] = NOPIN]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, chain, gen, wr, wv,
                 inst, delayed, rd, snapBad, curBad, recBad, oldFromStore, lateInstall,
                 replayed, rolledBack>>

\* Check a finished read of object o returning val.
Finish(r, o, val, lo, fromStore) ==
  /\ IF r \in CurReaders
     THEN /\ curBad' = (curBad \/ ~(AsOf(o, lo).v <= val /\ val <= AsOf(o, clock).v))
          /\ snapBad' = snapBad
     ELSE /\ snapBad' = (snapBad \/ val # AsOf(o, pin[r]).v)
          /\ curBad' = curBad
  /\ oldFromStore' = (oldFromStore \/ (fromStore /\ r \notin CurReaders /\ pin[r] < clock))
  /\ rd' = [rd EXCEPT ![r] = IdleRd]

ReadStart(r, o) ==
  /\ phase = "up" /\ act[r] /\ rd[r].ph = "idle"
  /\ IF chain[o] = <<>>
     THEN \* fast path: no entry, probe the generation, then read the home bytes
          /\ rd' = [rd EXCEPT ![r] = [ph |-> "probed", o |-> o, g |-> gen[o], lo |-> clock, v |-> NOVAL]]
          /\ UNCHANGED <<snapBad, curBad, oldFromStore>>
     ELSE \* locked path (shard read lock): one atomic step
          LET s == IF r \in CurReaders THEN clock ELSE pin[r]
              e == Vis(chain[o], s)
              val == IF e = 0 THEN NOVAL
                     ELSE IF BugReadHomeOld /\ r \notin CurReaders THEN home[o]
                     ELSE IF chain[o][e].body = HB THEN home[o] ELSE chain[o][e].body
          IN Finish(r, o, val, clock, e # 0 /\ chain[o][e].body # HB)
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, chain, gen, wr, wv,
                 inst, delayed, pin, act, lateInstall, recBad, replayed, rolledBack>>

ReadHome(r) ==
  /\ phase = "up" /\ rd[r].ph = "probed"
  /\ rd' = [rd EXCEPT ![r].ph = "read", ![r].v = home[rd[r].o]]
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, chain, gen, wr, wv,
                 inst, delayed, pin, act, snapBad, curBad, recBad, oldFromStore,
                 lateInstall, replayed, rolledBack>>

ReadCheck(r) ==
  /\ phase = "up" /\ rd[r].ph = "read"
  /\ IF gen[rd[r].o] = rd[r].g
     THEN Finish(r, rd[r].o, rd[r].v, rd[r].lo, FALSE)
     ELSE /\ rd' = [rd EXCEPT ![r] = IdleRd]      \* seqlock mismatch: retry
          /\ UNCHANGED <<snapBad, curBad, oldFromStore>>
  /\ UNCHANGED <<clock, nid, ab, cr, nb, phase, home, hist, ulog, rlog, chain, gen, wr, wv,
                 inst, delayed, pin, act, recBad, lateInstall, replayed, rolledBack>>

\* ------------------------------------------------------------ crash / recovery
Crash ==
  /\ phase = "up" /\ cr < MaxCrashes
  /\ cr' = cr + 1 /\ phase' = "down"
  /\ chain' = [o \in Objs |-> <<>>]
  /\ wr' = [o \in Objs |-> "idle"]
  /\ inst' = [o \in Objs |-> NOVAL]
  /\ delayed' = [o \in Objs |-> FALSE]
  /\ pin' = [r \in Readers |-> NOPIN]
  /\ act' = [r \in Readers |-> r \in CurReaders]
  /\ rd' = [r \in Readers |-> IdleRd]
  /\ UNCHANGED <<clock, nid, ab, nb, home, hist, ulog, rlog, gen, wv, snapBad, curBad,
                 recBad, oldFromStore, lateInstall, replayed, rolledBack>>

Replayed(o) == IF Scheme = "Undo" THEN home[o]
               ELSE IF rlog[o] = <<>> THEN home[o]
               ELSE IF BugRecoverOlder THEN rlog[o][1].v ELSE rlog[o][Len(rlog[o])].v

Recover ==
  /\ phase = "down"
  /\ phase' = "up"
  /\ IF Scheme = "Undo"
     THEN /\ home' = [o \in Objs |-> IF ulog[o] # NOVAL THEN ulog[o] ELSE home[o]]
          /\ ulog' = [o \in Objs |-> NOVAL]
          /\ rolledBack' = (rolledBack \/ \E o \in Objs : ulog[o] # NOVAL)
          /\ UNCHANGED <<rlog, replayed>>
     ELSE /\ home' = [o \in Objs |-> Replayed(o)]
          /\ rlog' = [o \in Objs |-> <<>>]
          /\ replayed' = (replayed \/ \E o \in Objs : rlog[o] # <<>>)
          /\ UNCHANGED <<ulog, rolledBack>>
  /\ recBad' = (recBad \/ \E o \in Objs :
                  (IF Scheme = "Undo" THEN IF ulog[o] # NOVAL THEN ulog[o] ELSE home[o]
                   ELSE Replayed(o)) # LastV(o))
  /\ UNCHANGED <<clock, nid, ab, cr, nb, hist, chain, gen, wr, wv, inst, delayed, pin, act, rd,
                 snapBad, curBad, oldFromStore, lateInstall>>

Next ==
  \/ \E o \in Objs : (Prepare(o) \/ HomeBegin(o) \/ HomeEnd(o) \/ Register(o) \/ Publish(o)
                     \/ Abort(o) \/ Install(o) \/ InstallFlip(o) \/ InstallWrite(o))
  \/ \E o \in Objs, i \in 2..(MaxCommits + 2) : Drop(o, i)
  \/ \E r \in Readers : (Begin(r) \/ End(r) \/ ReadHome(r) \/ ReadCheck(r))
  \/ \E r \in Readers, o \in Objs : ReadStart(r, o)
  \/ Crash \/ Recover

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ properties
Pins == {pin[r] : r \in {x \in Readers : pin[x] # NOPIN}}

TypeOK ==
  /\ clock \in 0..MaxCommits
  /\ phase \in {"up", "down"}
  /\ \A o \in Objs : /\ home[o] \in 0..(MaxCommits + MaxAborts) \cup {TORN}
                     /\ wr[o] \in {"idle", "prepared", "torn", "written", "ready"}
                     /\ Len(chain[o]) <= MaxCommits + 2
                     /\ \A i \in 1..Len(chain[o]) :
                          /\ chain[o][i].st \in 0..MaxCommits \cup {PEND}
                          /\ chain[o][i].body \in 0..(MaxCommits + MaxAborts) \cup {HB}
                     /\ Len(hist[o]) <= MaxCommits + 1
  /\ \A r \in Readers : /\ pin[r] \in 0..MaxCommits \cup {NOPIN}
                        /\ rd[r].ph \in {"idle", "probed", "read"}
  /\ \A r \in CurReaders : pin[r] = NOPIN

SnapshotReadsCorrect == ~snapBad
CurrentReadsCorrect  == ~curBad
RecoveryCommitted    == ~recBad

\* Every pin still reconstructs the version it needs from chain + home (all pins,
\* including the GC pin, whatever the retirement code looked at).
NoDropWhileNeeded ==
  \A o \in Objs, p \in Pins :
    IF chain[o] = <<>> THEN LastSt(o) <= p
    ELSE /\ Vis(chain[o], p) # 0
         /\ chain[o][Vis(chain[o], p)].st = AsOf(o, p).st

\* Redo: the home never runs ahead of a pin.
NoInstallWhileNeeded ==
  Scheme = "Redo" =>
    \A o \in Objs, p \in Pins :
      IF chain[o] = <<>> THEN LastSt(o) <= p
      ELSE HIdx(chain[o]) # 0 => chain[o][HIdx(chain[o])].st <= p

\* The committed entry marked InHome describes the bytes that are in the home.
InHomeEntryMatchesHome ==
  \A o \in Objs :
    (inst[o] = NOVAL /\ HIdx(chain[o]) # 0) =>
      (chain[o][HIdx(chain[o])].st # PEND =>
         home[o] = AsOf(o, chain[o][HIdx(chain[o])].st).v)

QuiescentHome ==
  phase = "up" =>
    \A o \in Objs : (chain[o] = <<>> /\ wr[o] = "idle" /\ inst[o] = NOVAL) => home[o] = LastV(o)

\* ------------------------------------------------------------ witnesses
NoOldStoreRead == ~oldFromStore
NoLateInstall  == ~lateInstall
NoReplay       == ~replayed
NoRollback     == ~rolledBack
=============================================================================
