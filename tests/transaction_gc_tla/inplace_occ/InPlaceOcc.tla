------------------------------ MODULE InPlaceOcc ------------------------------
(* In-place object homes (Undo, Redo) under concurrency-control policies whose
   reads do not exclude a committer (optimistic validation, timestamp
   ordering), single-version and MVCC. Item C of
   docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md.

   Three mechanisms, each with a flag that removes it (negative controls):

   1. Validated current reads (single-version). A read records the
      object's CC version first, then reads through the home version store:
      under the shard lock it takes the newest *committed* entry; a `Bytes`
      entry (an Undo pre-image while a writer is pending, a Redo image not
      installed yet) is the answer; an `InHome` entry (or no chain) means
      "read the home outside the lock and re-check the shard generation"
      (seqlock), retrying on a change.
   2. The commit latch (`OptimisticCertificationAuthority` permit): shared on
      the read set, exclusive on the write set, from certification until
      after the CC version bump (single-version) or the stamp (MVCC). Every
      MVCC commit and every single-version commit of a certifying policy
      takes it; the model takes it for every writer.
   3. Version validation at commit (single-version: recorded CC version ==
      current; MVCC: newest committed stamp of every read and written object
      <= snapshot, first committer wins).

   Values are writer ids (`Val(t)`); every object starts at `Val(0)`. A home
   being written is `TORN`; any read of the home that overlaps a home write
   returns `TORN` (`hw` counts home mutations). *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Scheme,             \* "Undo" or "Redo"
    Mvcc,               \* TRUE: snapshot reads, first-committer-wins
    MaxFails,           \* writer failures before the commit point
    \* Negative controls (TRUE in the safe configurations).
    ValidatedRead,      \* FALSE: read the home directly, no store, no re-check
    Recheck,            \* FALSE: consult the store, but do not re-check gen
    SkipPending,        \* FALSE: a pending head counts as the visible version
    RegisterFirst,      \* FALSE: Undo writes the homes, then registers
    VersionFirst,       \* FALSE: the CC version is recorded after the bytes
    BumpBeforeRelease,  \* FALSE: the latch is released before the CC bump
    WriteLatch,         \* FALSE: writers take the latch shared on writes
    InstallGate         \* FALSE: Redo installs ignore MVCC snapshots

Objs == {"o1", "o2"}
Txns == {1, 2, 3}
\* T1 and T2 both write o1 (per-object commit order, R10); T2 writes o2,
\* which T1 read (an rw conflict); T3 only reads.
R(t) == {"o1", "o2"}
W(t) == CASE t = 1 -> {"o1"} [] t = 2 -> {"o1", "o2"} [] t = 3 -> {}

\* Object values are strings (the writer's id), so they compare with the markers.
Val(t) == CASE t = 0 -> "v0" [] t = 1 -> "v1" [] t = 2 -> "v2" [] t = 3 -> "v3"
NONE == "none"
TORN == "torn"
NV == "not-visible"
INF == 1000

VARIABLES home, hw, chain, gen, ver, clock, hist, latch, installing, inst,
          tx, fails, bad, retries, preReads
vars == <<home, hw, chain, gen, ver, clock, hist, latch, installing, inst,
          tx, fails, bad, retries, preReads>>

LastVal(o) == hist[o][Len(hist[o])].v
LastTs(o) == hist[o][Len(hist[o])].ts
ValAt(o, s) ==
    LET is == {i \in 1..Len(hist[o]) : hist[o][i].ts <= s}
    IN hist[o][CHOOSE i \in is : \A j \in is : j <= i].v
Committed(e) == e.st = "C"

\* Position of the entry visible at stamp s (newest first), 0 if none.
VisPos(c, s) ==
    LET ps == {i \in 1..Len(c) :
                 \/ Committed(c[i]) /\ c[i].ts <= s
                 \/ ~SkipPending /\ c[i].st = "P"}
    IN IF ps = {} THEN 0 ELSE CHOOSE i \in ps : \A j \in ps : i <= j

Active(t) == tx[t].ph \notin {"idle", "done", "aborted"}
Horizon == IF ~(Mvcc /\ InstallGate) \/ {t \in Txns : Active(t)} = {}
           THEN INF
           ELSE CHOOSE s \in {tx[t].snap : t \in {u \in Txns : Active(u)}} :
                  \A u \in Txns : Active(u) => s <= tx[u].snap

\* A chain is released once it is collapsed to one committed InHome entry
\* (single-version, no pin: `release_collapsed_object`).
Collapse(c) == IF ~Mvcc /\ Len(c) = 1 /\ Committed(c[1]) /\ c[1].b = "H"
               THEN <<>> ELSE c

IdleTx == [ph |-> "idle", snap |-> 0, rv |-> [o \in Objs |-> 0],
           val |-> [o \in Objs |-> NONE], st |-> [o \in Objs |-> "idle"],
           g |-> [o \in Objs |-> 0], h1 |-> [o \in Objs |-> 0],
           wst |-> [o \in Objs |-> "no"], reg |-> FALSE]

Init ==
    /\ home = [o \in Objs |-> Val(0)]
    /\ hw = [o \in Objs |-> 0]
    /\ chain = [o \in Objs |-> <<>>]
    /\ gen = [o \in Objs |-> 0]
    /\ ver = [o \in Objs |-> 0]
    /\ clock = 0
    /\ hist = [o \in Objs |-> <<[ts |-> 0, v |-> Val(0)]>>]
    /\ latch = [o \in Objs |-> [x |-> 0, s |-> {}]]
    /\ installing = [o \in Objs |-> FALSE]
    /\ inst = [o \in Objs |-> 0]
    /\ tx = [t \in Txns |-> IdleTx]
    /\ fails = 0
    /\ bad = FALSE
    /\ retries = 0
    /\ preReads = 0

Begin(t) ==
    /\ tx[t].ph = "idle"
    /\ tx' = [tx EXCEPT ![t].ph = "run", ![t].snap = clock]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

------------------------------------------------------------------------------
\* Single-version validated read: Acquire (CC version), Gen, Probe (store,
\* under the shard read lock), Home1/Home2 (home bytes outside the lock), the
\* generation re-check in Home2.

\* With `VersionFirst` the CC version was recorded by Acquire; otherwise it
\* is recorded by a separate later step (Record), as a caller that asked the
\* policy after the bytes would.
Finish(t, o, v) ==
    tx' = [tx EXCEPT ![t].val[o] = v,
                     ![t].st[o] = IF VersionFirst THEN "done" ELSE "record"]

Record(t, o) ==
    /\ tx[t].st[o] = "record"
    /\ tx' = [tx EXCEPT ![t].rv[o] = ver[o], ![t].st[o] = "done"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

Acquire(t, o) ==
    /\ ~Mvcc /\ tx[t].ph = "run" /\ o \in R(t) /\ tx[t].st[o] = "idle"
    /\ tx' = [tx EXCEPT ![t].rv[o] = IF VersionFirst THEN ver[o] ELSE 0,
                        ![t].st[o] = "gen"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

Gen(t, o) ==
    /\ tx[t].st[o] = "gen"
    /\ tx' = [tx EXCEPT ![t].g[o] = gen[o],
                        ![t].st[o] = IF ValidatedRead THEN "probe" ELSE "home1"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

Probe(t, o) ==
    /\ tx[t].st[o] = "probe"
    /\ ~installing[o]                       \* the installer holds the write lock
    /\ LET c == chain[o]
           p == VisPos(c, INF)
       IN IF c # <<>> /\ p # 0 /\ c[p].b # "H"
          THEN /\ Finish(t, o, c[p].b)
               /\ preReads' = preReads + (IF c[1].st = "P" THEN 1 ELSE 0)
          ELSE /\ tx' = [tx EXCEPT ![t].st[o] = "home1"]
               /\ UNCHANGED preReads
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries>>

Home1(t, o) ==
    /\ tx[t].st[o] = "home1"
    /\ tx' = [tx EXCEPT ![t].h1[o] = IF home[o] = TORN THEN INF ELSE hw[o],
                        ![t].st[o] = "home2"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

Home2(t, o) ==
    /\ tx[t].st[o] = "home2"
    /\ LET v == IF tx[t].h1[o] = hw[o] /\ home[o] # TORN THEN home[o] ELSE TORN
       IN IF ValidatedRead /\ Recheck /\ gen[o] # tx[t].g[o]
          THEN /\ tx' = [tx EXCEPT ![t].st[o] = "gen"]
               /\ retries' = retries + 1
          ELSE /\ Finish(t, o, v)
               /\ UNCHANGED retries
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, preReads>>

\* MVCC snapshot read: one step under the domains lock (which every MVCC
\* registration takes) and the shard read lock (which every install takes).
SnapRead(t, o) ==
    /\ Mvcc /\ tx[t].ph = "run" /\ o \in R(t) /\ tx[t].st[o] = "idle"
    /\ ~installing[o]
    /\ LET c == chain[o]
           p == VisPos(c, tx[t].snap)
           v == IF c = <<>> THEN home[o]
                ELSE IF p = 0 THEN NV
                ELSE IF c[p].b = "H" THEN home[o] ELSE c[p].b
       IN tx' = [tx EXCEPT ![t].val[o] = v, ![t].st[o] = "done"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

------------------------------------------------------------------------------
\* Commit: latch, validate, then the scheme's writes.

AllRead(t) == \A o \in R(t) : tx[t].st[o] = "done"
Mode(t, o) == IF o \in W(t) /\ WriteLatch THEN "x" ELSE "s"
Compatible(t, o) ==
    IF Mode(t, o) = "x" THEN latch[o].x = 0 /\ latch[o].s = {}
    ELSE latch[o].x = 0
Footprint(t) == R(t) \cup W(t)
Released(t) ==
    [o \in Objs |-> [x |-> IF latch[o].x = t THEN 0 ELSE latch[o].x,
                     s |-> latch[o].s \ {t}]]

\* An MVCC read-only transaction commits without certification.
ReadOnlyMvcc(t) ==
    /\ Mvcc /\ tx[t].ph = "run" /\ W(t) = {} /\ AllRead(t)
    /\ tx' = [tx EXCEPT ![t].ph = "done"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, fails, bad, retries, preReads>>

Latch(t) ==
    /\ tx[t].ph = "run" /\ AllRead(t) /\ ~(Mvcc /\ W(t) = {})
    /\ \A o \in Footprint(t) : Compatible(t, o)
    /\ latch' = [o \in Objs |->
                   IF o \notin Footprint(t) THEN latch[o]
                   ELSE IF Mode(t, o) = "x" THEN [latch[o] EXCEPT !.x = t]
                   ELSE [latch[o] EXCEPT !.s = @ \cup {t}]]
    /\ tx' = [tx EXCEPT ![t].ph = "certified"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, installing, inst,
                   fails, bad, retries, preReads>>

Validate(t) ==
    /\ tx[t].ph = "certified"
    /\ LET ok == IF Mvcc THEN \A o \in Footprint(t) : LastTs(o) <= tx[t].snap
                 ELSE \A o \in R(t) : tx[t].rv[o] = ver[o]
       IN IF ~ok
          THEN /\ tx' = [tx EXCEPT ![t].ph = "aborted"]
               /\ latch' = Released(t)
               /\ UNCHANGED bad
          ELSE /\ bad' = (bad \/ \E o \in R(t) : tx[t].val[o] # LastVal(o))
               /\ IF W(t) = {}
                  THEN /\ tx' = [tx EXCEPT ![t].ph = "done"]
                       /\ latch' = Released(t)
                  ELSE /\ tx' = [tx EXCEPT ![t].ph = "validated"]
                       /\ UNCHANGED latch
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, installing, inst,
                   fails, retries, preReads>>

BumpGen(os) == [o \in Objs |-> IF o \in os THEN gen[o] + 1 ELSE gen[o]]

\* ---- Undo ---------------------------------------------------------------

\* Push a pending (t, InHome) head; the committed InHome head below becomes
\* Bytes(before), `before` being the committed value (`update.before`).
UndoReg(t, o) ==
    LET head == [c |-> t, st |-> "P", ts |-> 0, b |-> "H"]
    IN IF chain[o] = <<>>
       THEN <<head, [c |-> 0, st |-> "C", ts |-> LastTs(o), b |-> LastVal(o)]>>
       ELSE <<head>> \o [i \in 1..Len(chain[o]) |->
                           IF i = 1 THEN [chain[o][1] EXCEPT !.b = LastVal(o)]
                           ELSE chain[o][i]]

UndoRegister(t) ==
    /\ Scheme = "Undo" /\ ~tx[t].reg
    /\ IF RegisterFirst THEN tx[t].ph = "validated"
       ELSE tx[t].ph = "validated" /\ \A o \in W(t) : tx[t].wst[o] = "done"
    /\ chain' = [o \in Objs |-> IF o \in W(t) THEN UndoReg(t, o) ELSE chain[o]]
    /\ gen' = BumpGen(W(t))
    /\ tx' = [tx EXCEPT ![t].reg = TRUE, ![t].ph = "registered"]
    /\ UNCHANGED <<home, hw, ver, clock, hist, latch, installing, inst, fails,
                   bad, retries, preReads>>

HomeBegin(t, o) ==
    /\ Scheme = "Undo" /\ o \in W(t) /\ tx[t].wst[o] = "no"
    /\ IF RegisterFirst THEN tx[t].ph = "registered" ELSE tx[t].ph = "validated"
    /\ home' = [home EXCEPT ![o] = TORN]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ tx' = [tx EXCEPT ![t].wst[o] = "torn"]
    /\ UNCHANGED <<chain, gen, ver, clock, hist, latch, installing, inst,
                   fails, bad, retries, preReads>>

HomeEnd(t, o) ==
    /\ Scheme = "Undo" /\ tx[t].wst[o] = "torn"
    /\ tx[t].ph \in {"registered", "validated"}
    /\ home' = [home EXCEPT ![o] = Val(t)]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ tx' = [tx EXCEPT ![t].wst[o] = "done"]
    /\ UNCHANGED <<chain, gen, ver, clock, hist, latch, installing, inst,
                   fails, bad, retries, preReads>>

\* The commit point: stamp the pending heads; single-version drops the
\* pre-images (no pin) and releases the collapsed chains.
StampOwn(c, t, s) ==
    [i \in 1..Len(c) |-> IF c[i].c = t /\ c[i].st = "P"
                         THEN [c[i] EXCEPT !.st = "C", !.ts = s] ELSE c[i]]
\* Single-version, no pin: keep the entries down to the newest committed one
\* (`publish_object` drops the pre-images), then release a collapsed chain.
FirstCommitted(c) == CHOOSE i \in 1..Len(c) : Committed(c[i]) /\ \A j \in 1..(i-1) : ~Committed(c[j])
Prune(c) == IF \E i \in 1..Len(c) : Committed(c[i])
            THEN Collapse(SubSeq(c, 1, FirstCommitted(c))) ELSE c
DropOwn(c, t) == SelectSeq(c, LAMBDA e : ~(e.c = t /\ e.st = "P"))
\* A writer's update is a read-modify-write of the value it read: the value
\* it overwrites at its commit point must be the one it read (no lost update).
LostUpdate(t) == \E o \in W(t) : tx[t].val[o] # LastVal(o)

UndoLp(t) ==
    /\ Scheme = "Undo" /\ tx[t].ph = "registered"
    /\ \A o \in W(t) : tx[t].wst[o] = "done"
    /\ clock' = clock + 1
    /\ chain' = [o \in Objs |->
                   IF o \notin W(t) THEN chain[o]
                   ELSE IF Mvcc THEN StampOwn(chain[o], t, clock + 1)
                   ELSE Prune(StampOwn(chain[o], t, clock + 1))]
    /\ gen' = BumpGen(W(t))
    /\ hist' = [o \in Objs |-> IF o \in W(t)
                               THEN Append(hist[o], [ts |-> clock + 1, v |-> Val(t)])
                               ELSE hist[o]]
    /\ bad' = (bad \/ LostUpdate(t))
    /\ tx' = [tx EXCEPT ![t].ph = "lp"]
    /\ UNCHANGED <<home, hw, ver, latch, installing, inst, fails,
                   retries, preReads>>

UndoFail(t) ==
    /\ Scheme = "Undo" /\ tx[t].ph = "registered" /\ fails < MaxFails
    /\ fails' = fails + 1
    /\ tx' = [tx EXCEPT ![t].ph = "failing"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, latch, installing,
                   inst, bad, retries, preReads>>

RestoreBegin(t, o) ==
    /\ tx[t].ph = "failing" /\ tx[t].wst[o] \in {"torn", "done"}
    /\ home' = [home EXCEPT ![o] = TORN]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ tx' = [tx EXCEPT ![t].wst[o] = "rtorn"]
    /\ UNCHANGED <<chain, gen, ver, clock, hist, latch, installing, inst,
                   fails, bad, retries, preReads>>

RestoreEnd(t, o) ==
    /\ tx[t].ph = "failing" /\ tx[t].wst[o] = "rtorn"
    /\ home' = [home EXCEPT ![o] = LastVal(o)]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ tx' = [tx EXCEPT ![t].wst[o] = "no"]
    /\ UNCHANGED <<chain, gen, ver, clock, hist, latch, installing, inst,
                   fails, bad, retries, preReads>>

\* After every restore: pop the pending head, flip the pre-image back.
Unfreeze(c, t) ==
    LET p == CHOOSE i \in 1..Len(c) : c[i].c = t /\ c[i].st = "P"
        rest == DropOwn(c, t)
    IN Collapse([rest EXCEPT ![p] = [@ EXCEPT !.b = "H"]])

UndoFlip(t) ==
    /\ tx[t].ph = "failing" /\ \A o \in W(t) : tx[t].wst[o] = "no"
    /\ chain' = [o \in Objs |-> IF o \in W(t) THEN Unfreeze(chain[o], t) ELSE chain[o]]
    /\ gen' = BumpGen(W(t))
    /\ latch' = Released(t)
    /\ tx' = [tx EXCEPT ![t].ph = "aborted"]
    /\ UNCHANGED <<home, hw, ver, clock, hist, installing, inst, fails, bad,
                   retries, preReads>>

\* ---- Redo ---------------------------------------------------------------

RedoReg(t, o) ==
    <<[c |-> t, st |-> "P", ts |-> 0, b |-> Val(t)]>> \o
      (IF chain[o] = <<>> THEN <<[c |-> 0, st |-> "C", ts |-> LastTs(o), b |-> "H"]>>
       ELSE chain[o])

RedoRegister(t) ==
    /\ Scheme = "Redo" /\ tx[t].ph = "validated"
    /\ chain' = [o \in Objs |-> IF o \in W(t) THEN RedoReg(t, o) ELSE chain[o]]
    /\ gen' = BumpGen(W(t))
    /\ tx' = [tx EXCEPT ![t].reg = TRUE, ![t].ph = "registered"]
    /\ UNCHANGED <<home, hw, ver, clock, hist, latch, installing, inst, fails,
                   bad, retries, preReads>>

RedoFail(t) ==
    /\ Scheme = "Redo" /\ tx[t].ph = "registered" /\ fails < MaxFails
    /\ fails' = fails + 1
    /\ chain' = [o \in Objs |-> IF o \in W(t)
                                THEN Collapse(DropOwn(chain[o], t))
                                ELSE chain[o]]
    /\ gen' = BumpGen(W(t))
    /\ latch' = Released(t)
    /\ tx' = [tx EXCEPT ![t].ph = "aborted"]
    /\ UNCHANGED <<home, hw, ver, clock, hist, installing, inst, bad, retries,
                   preReads>>

RedoLp(t) ==
    /\ Scheme = "Redo" /\ tx[t].ph = "registered"
    /\ clock' = clock + 1
    /\ chain' = [o \in Objs |-> IF o \in W(t) THEN StampOwn(chain[o], t, clock + 1)
                                ELSE chain[o]]
    /\ hist' = [o \in Objs |-> IF o \in W(t)
                               THEN Append(hist[o], [ts |-> clock + 1, v |-> Val(t)])
                               ELSE hist[o]]
    /\ bad' = (bad \/ LostUpdate(t))
    /\ tx' = [tx EXCEPT ![t].ph = "lp"]
    /\ UNCHANGED <<home, hw, gen, ver, latch, installing, inst, fails,
                   retries, preReads>>

\* Install (any Store's service point, or the committer itself): the newest
\* committed image above the InHome entry that the horizon allows. The shard
\* write lock is held from InstallBegin to InstallEnd; the generation is
\* bumped before the write and after the flip.
InHomePos(c) == CHOOSE i \in 1..Len(c) : c[i].b = "H"
Eligible(o) ==
    LET c == chain[o]
    IN IF c = <<>> THEN {}
       ELSE {i \in 1..(InHomePos(c) - 1) : Committed(c[i]) /\ c[i].ts <= Horizon}

InstallBegin(o) ==
    /\ Scheme = "Redo" /\ ~installing[o] /\ Eligible(o) # {}
    /\ LET i == CHOOSE i \in Eligible(o) : \A j \in Eligible(o) : i <= j
       IN inst' = [inst EXCEPT ![o] = chain[o][i].ts]
    /\ installing' = [installing EXCEPT ![o] = TRUE]
    /\ gen' = [gen EXCEPT ![o] = @ + 1]
    /\ home' = [home EXCEPT ![o] = TORN]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ UNCHANGED <<chain, ver, clock, hist, latch, tx, fails, bad, retries,
                   preReads>>

InstallEnd(o) ==
    /\ installing[o]
    /\ LET c == chain[o]
           i == CHOOSE i \in 1..Len(c) : Committed(c[i]) /\ c[i].ts = inst[o]
       IN /\ home' = [home EXCEPT ![o] = c[i].b]
          /\ chain' = [chain EXCEPT ![o] =
                         Collapse([j \in 1..i |-> IF j = i THEN [c[i] EXCEPT !.b = "H"]
                                                  ELSE c[j]])]
    /\ hw' = [hw EXCEPT ![o] = @ + 1]
    /\ gen' = [gen EXCEPT ![o] = @ + 1]
    /\ installing' = [installing EXCEPT ![o] = FALSE]
    /\ inst' = [inst EXCEPT ![o] = 0]
    /\ UNCHANGED <<ver, clock, hist, latch, tx, fails, bad, retries, preReads>>

\* ---- After the commit point: CC version bump, latch release ---------------

Bump(t) ==
    /\ tx[t].ph = IF BumpBeforeRelease THEN "lp" ELSE "released"
    /\ ver' = [o \in Objs |-> IF o \in W(t) THEN ver[o] + 1 ELSE ver[o]]
    /\ tx' = [tx EXCEPT ![t].ph = IF BumpBeforeRelease THEN "bumped" ELSE "done"]
    /\ UNCHANGED <<home, hw, chain, gen, clock, hist, latch, installing, inst,
                   fails, bad, retries, preReads>>

Release(t) ==
    /\ tx[t].ph = IF BumpBeforeRelease THEN "bumped" ELSE "lp"
    /\ latch' = Released(t)
    /\ tx' = [tx EXCEPT ![t].ph = IF BumpBeforeRelease THEN "done" ELSE "released"]
    /\ UNCHANGED <<home, hw, chain, gen, ver, clock, hist, installing, inst,
                   fails, bad, retries, preReads>>

Next ==
    \/ \E t \in Txns :
         \/ Begin(t) \/ Latch(t) \/ Validate(t) \/ ReadOnlyMvcc(t)
         \/ UndoRegister(t) \/ UndoLp(t) \/ UndoFail(t) \/ UndoFlip(t)
         \/ RedoRegister(t) \/ RedoFail(t) \/ RedoLp(t)
         \/ Bump(t) \/ Release(t)
         \/ \E o \in Objs :
              \/ Acquire(t, o) \/ Gen(t, o) \/ Probe(t, o) \/ Home1(t, o)
              \/ Home2(t, o) \/ Record(t, o) \/ SnapRead(t, o)
              \/ HomeBegin(t, o) \/ HomeEnd(t, o)
              \/ RestoreBegin(t, o) \/ RestoreEnd(t, o)
    \/ \E o \in Objs : InstallBegin(o) \/ InstallEnd(o)

Spec == Init /\ [][Next]_vars

------------------------------------------------------------------------------
\* Invariants

\* No read returns bytes of a home being written (the opacity guarantee that
\* matters for the host: a doomed transaction never decodes a torn record).
NoTornRead == \A t \in Txns, o \in Objs : tx[t].val[o] # TORN

\* Every value a read returns is committed when it is returned (no dirty
\* read, even in a transaction that later aborts).
CommittedVals(o) == {hist[o][i].v : i \in 1..Len(hist[o])}
ReadsCommitted ==
    \A t \in Txns, o \in Objs :
        tx[t].val[o] \in {NONE} \cup CommittedVals(o)

\* A transaction that passes validation read exactly the newest committed
\* values; the latch keeps them newest until it releases it, so the commit
\* order is a serial order.
Serializable == ~bad

\* R10: per-object commit order equals stamp order (chains newest first).
StampOrder ==
    \A o \in Objs :
        \A i, j \in 1..Len(chain[o]) :
            (i < j /\ Committed(chain[o][i]) /\ Committed(chain[o][j]))
                => chain[o][i].ts > chain[o][j].ts

\* MVCC: a snapshot read returns the value committed as of its snapshot.
SnapshotReadsCorrect ==
    Mvcc => \A t \in Txns, o \in Objs :
              tx[t].val[o] \in {NONE} \/ tx[t].val[o] = ValAt(o, tx[t].snap)

\* With no Undo writer between its first home write and its commit point or
\* restore, an Undo home holds the newest committed value.
QuiescentUndoHome ==
    Scheme = "Undo" =>
      \A o \in Objs :
        (\A t \in Txns : tx[t].wst[o] = "no" \/ tx[t].ph \in {"lp", "bumped", "released", "done"})
          => home[o] = LastVal(o)

\* Witnesses (expected to be violated: the scenario is reachable).
NoRetry == retries = 0
NoPendingBypass == preReads = 0
NoUndoFailure == fails = 0
NoTwoCommits == clock < 2
NoHomeWrite == \A o \in Objs : hw[o] = 0
\* A snapshot read answered by an older committed version than the newest.
NoOldSnapshotRead ==
    \A t \in Txns, o \in Objs :
        (Mvcc /\ tx[t].val[o] \notin {NONE, NV}) => tx[t].val[o] = LastVal(o)
==============================================================================
