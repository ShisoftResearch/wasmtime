------------------------- MODULE InPlaceOffsetMove -------------------------
(* The offset moving epoch over in-place homes, as implemented in phase 4 of
   docs/shisoft/2026-11-20-inplace-offset-design.md (sibling of
   ../inplace_offset_homes, whose Move is one atomic step with a recorded
   floor). What this spec adds:

   - the epoch in its three durable steps: copies written (not selected),
     the moving seal (selects the copies; its cut is the image floor:
     recovery under it replays no entry logged before it), retirement of
     the old homes; a crash between any two;
   - image bodies that outlive a crash: recovery repairs the homes from
     them but no later retirement ever retires them (leftovers);
   - recovery's home repair keyed by object identity, applied to the
     object's selected home whatever its location (the implementation's
     RecoveredObjectHomeRepair; copies keep their record version, so the
     version check does not tell a pre-move image from a post-move one);
   - the admission as implemented: no commit in flight, the store drained
     (no uninstalled Redo image), and every image body of this process's
     commits retired; leftovers of an earlier process do not block it,
     rule (b) (the seal's cut) alone protects recovery from them.

   Pins and snapshots are ../inplace_offset_homes' (its bad_move_with_pin cases);
   promotions, the cache and reclamation too. *)
EXTENDS Integers, FiniteSets

CONSTANTS Scheme, Objs, Locs, MaxGen, MaxCommits, MaxCrashes, MaxMoves,
          BugNoCut,          \* recovery replays images logged before the moving seal
          BugKeepBodies,     \* admission ignores live bodies of this process's commits
          BugUndrained,      \* admission ignores uninstalled Redo images
          StrictBodies       \* admission also waits for leftovers (design's literal rule (a))

ASSUME Scheme \in {"Undo", "Redo"} /\ Objs = {"a", "b"} /\ {1, 2} \subseteq Locs

Null == [l |-> 0, g |-> 0]
Gens == 0..(MaxGen + 1)
Words == {Null} \cup [l : Locs, g : Gens]
NoTx == [ph |-> "none", o |-> "none", tgt |-> "none", tx |-> 0]

VARIABLES
  rec,        \* durable records [Locs -> [st, g, obj, pay]]; st: free | live | copy
  log,        \* durable image entries [tx, o, pay, kind, live, boot]
  committed,  \* durable commit points
  floor,      \* durable: entries with tx <= floor precede the selected seal's cut
  dhome,      \* durable: the home recovery selects per object (old homes or sealed copies)
  homeOf,     \* RAM: each object's current home word
  copyOf,     \* RAM/durable while moving: the copy word of each object
  mv,         \* moving phase: none | copied | sealed
  uninst,     \* RAM (Redo): committed images not installed yet, by transaction
  want,       \* ghost: newest committed [ref (object or "null"), val] per object
  wtx, txCount, crashes, moves,
  boot,       \* transaction count when this process started (last crash)
  wLeftoverMove, wCrashCopied, wCrashSealed, wReplayAfterMove, wDeferred

vars == <<rec, log, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, wtx,
          txCount, crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
          wReplayAfterMove, wDeferred>>

Word(l) == [l |-> l, g |-> rec[l].g]
Resolves(w) == w # Null /\ rec[w.l].st = "live" /\ rec[w.l].g = w.g
DecodeWord(w) == IF w = Null THEN "null" ELSE IF Resolves(w) THEN rec[w.l].obj ELSE "dangling"
FreeLocs == {l \in Locs : rec[l].st = "free" /\ rec[l].g <= MaxGen}
MaxBy(S, f(_)) == CHOOSE x \in S : \A y \in S : f(y) <= f(x)

\* Redo current read: the newest uninstalled committed image of o, else the home.
Uninst(o) == {e \in log : e.tx \in uninst /\ e.o = o}
CurrentPay(o) ==
  IF Scheme = "Redo" /\ Uninst(o) # {}
  THEN MaxBy(Uninst(o), LAMBDA e : e.tx).pay
  ELSE rec[homeOf[o].l].pay

\* ------------------------------------------------------------ init
Init ==
  /\ rec = [l \in Locs |->
       [st |-> IF l \in {1, 2} THEN "live" ELSE "free", g |-> 0,
        obj |-> IF l = 1 THEN "a" ELSE IF l = 2 THEN "b" ELSE "none",
        pay |-> [ref |-> Null, val |-> 0]]]
  /\ log = {} /\ committed = {} /\ floor = 0
  /\ dhome = [o \in Objs |-> [l |-> IF o = "a" THEN 1 ELSE 2, g |-> 0]]
  /\ homeOf = dhome
  /\ copyOf = [o \in Objs |-> Null]
  /\ mv = "none" /\ uninst = {}
  /\ want = [o \in Objs |-> [ref |-> "null", val |-> 0]]
  /\ wtx = NoTx /\ txCount = 0 /\ crashes = 0 /\ moves = 0 /\ boot = 0
  /\ wLeftoverMove = FALSE /\ wCrashCopied = FALSE /\ wCrashSealed = FALSE
  /\ wReplayAfterMove = FALSE /\ wDeferred = FALSE

\* ------------------------------------------------------------ the writer
\* One writer (lock-based): o.ref := tgt (null, o itself, or another object),
\* o.val := tx. No commit while the epoch runs (the exclusive admission).
Begin(o, tgt) ==
  /\ wtx.ph = "none" /\ mv = "none" /\ txCount < MaxCommits
  /\ wtx' = [ph |-> "begun", o |-> o, tgt |-> tgt, tx |-> txCount + 1]
  /\ txCount' = txCount + 1
  /\ UNCHANGED <<rec, log, committed, floor, dhome, homeOf, copyOf, mv, uninst, want,
                 crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

NewPay == [ref |-> IF wtx.tgt = "null" THEN Null ELSE homeOf[wtx.tgt], val |-> wtx.tx]
Home == homeOf[wtx.o]

\* Undo logs the home's before-image; Redo the after-image.
LogImage ==
  /\ wtx.ph = "begun"
  /\ log' = log \cup {[tx |-> wtx.tx, o |-> wtx.o,
                       pay |-> IF Scheme = "Undo" THEN rec[Home.l].pay ELSE NewPay,
                       kind |-> IF Scheme = "Undo" THEN "undo" ELSE "redo",
                       live |-> TRUE, boot |-> boot]}
  /\ wtx' = [wtx EXCEPT !.ph = IF Scheme = "Undo" THEN "logged" ELSE "ready"]
  /\ UNCHANGED <<rec, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, txCount,
                 crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

WriteHome ==
  /\ Scheme = "Undo" /\ wtx.ph = "logged"
  /\ rec' = [rec EXCEPT ![Home.l].pay = NewPay]
  /\ wtx' = [wtx EXCEPT !.ph = "ready"]
  /\ UNCHANGED <<log, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, txCount,
                 crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

Lp ==
  /\ wtx.ph = "ready"
  /\ committed' = committed \cup {wtx.tx}
  /\ want' = [want EXCEPT ![wtx.o] = [ref |-> wtx.tgt, val |-> wtx.tx]]
  /\ uninst' = IF Scheme = "Redo" THEN uninst \cup {wtx.tx} ELSE uninst
  /\ wtx' = [wtx EXCEPT !.ph = "lp"]
  /\ UNCHANGED <<rec, log, floor, dhome, homeOf, copyOf, mv, txCount, crashes, moves,
                 boot, wLeftoverMove, wCrashCopied, wCrashSealed, wReplayAfterMove,
                 wDeferred>>

\* Undo retires its body at the end of the commit; the lock is released.
Finish ==
  /\ wtx.ph = "lp"
  /\ log' = IF Scheme = "Undo"
            THEN {IF e.tx = wtx.tx THEN [e EXCEPT !.live = FALSE] ELSE e : e \in log}
            ELSE log
  /\ wtx' = NoTx
  /\ UNCHANGED <<rec, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, txCount,
                 crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

\* Redo: install the oldest uninstalled image into its object's current home.
Install ==
  /\ Scheme = "Redo" /\ uninst # {} /\ mv = "none"
  /\ LET t == MaxBy(uninst, LAMBDA x : 0 - x)
         e == CHOOSE x \in log : x.tx = t
     IN /\ rec' = [rec EXCEPT ![homeOf[e.o].l].pay = e.pay]
        /\ uninst' = uninst \ {t}
  /\ UNCHANGED <<log, committed, floor, dhome, homeOf, copyOf, mv, want, wtx, txCount,
                 crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

\* Redo: retire an installed image's body. Only this process's commits: a
\* body left live by a crash is never retired (DeferredRedoRetirement is RAM).
RetireImage ==
  /\ Scheme = "Redo"
  /\ \E e \in log :
       /\ e.live /\ e.boot = boot /\ e.tx \in committed /\ e.tx \notin uninst
       /\ log' = (log \ {e}) \cup {[e EXCEPT !.live = FALSE]}
  /\ UNCHANGED <<rec, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, wtx,
                 txCount, crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove, wDeferred>>

\* ------------------------------------------------------------ the moving epoch
OwnBodies == {e \in log : e.live /\ e.boot = boot}
Leftovers == {e \in log : e.live /\ e.boot # boot}
Admitted ==
  /\ wtx.ph = "none" /\ mv = "none" /\ moves < MaxMoves
  /\ uninst = {} \/ BugUndrained
  /\ OwnBodies = {} \/ BugKeepBodies
  /\ Leftovers = {} \/ ~StrictBodies

Rewrite(p, f) ==
  [p EXCEPT !.ref = IF Resolves(p.ref) THEN f[rec[p.ref.l].obj] ELSE p.ref]

\* Step 1: copy every home to a fresh location (copies are not selected yet).
MoveCopy ==
  /\ Admitted
  /\ Cardinality(FreeLocs) >= Cardinality(Objs)
  /\ \E f \in [Objs -> FreeLocs] :
       /\ \A x, y \in Objs : x # y => f[x] # f[y]
       /\ LET w == [o \in Objs |-> [l |-> f[o], g |-> rec[f[o]].g]] IN
          /\ rec' = [l \in Locs |->
                IF \E o \in Objs : f[o] = l
                THEN LET o == CHOOSE o \in Objs : f[o] = l IN
                     [st |-> "copy", g |-> rec[l].g, obj |-> o,
                      pay |-> Rewrite(rec[homeOf[o].l].pay, w)]
                ELSE rec[l]]
          /\ copyOf' = w
  /\ mv' = "copied"
  /\ UNCHANGED <<log, committed, floor, dhome, homeOf, uninst, want, wtx, txCount, crashes,
                 moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed, wReplayAfterMove,
                 wDeferred>>

\* Step 2: the moving seal selects the copies; its cut is the image floor.
MoveSeal ==
  /\ mv = "copied"
  /\ rec' = [l \in Locs |-> IF rec[l].st = "copy" THEN [rec[l] EXCEPT !.st = "live"]
                            ELSE rec[l]]
  /\ dhome' = copyOf /\ homeOf' = copyOf
  /\ floor' = txCount
  /\ mv' = "sealed"
  /\ wLeftoverMove' = (wLeftoverMove \/ Leftovers # {})
  /\ UNCHANGED <<log, committed, copyOf, uninst, want, wtx, txCount, crashes, moves, boot,
                 wCrashCopied, wCrashSealed, wReplayAfterMove, wDeferred>>

\* Step 3: retire the old homes (generation bump: their words dangle).
OldHome(l) == rec[l].st = "live" /\ \A o \in Objs : copyOf[o].l # l
MoveRetire ==
  /\ mv = "sealed"
  /\ rec' = [l \in Locs |-> IF OldHome(l)
                            THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = "none"]
                            ELSE rec[l]]
  /\ mv' = "none" /\ moves' = moves + 1 /\ copyOf' = [o \in Objs |-> Null]
  /\ UNCHANGED <<log, committed, floor, dhome, homeOf, uninst, want, wtx, txCount, crashes,
                 boot, wLeftoverMove, wCrashCopied, wCrashSealed, wReplayAfterMove, wDeferred>>

\* Witness: the epoch would run but for a live body of this process.
NoteDeferred ==
  /\ ~wDeferred /\ wtx.ph = "none" /\ mv = "none" /\ moves < MaxMoves
  /\ uninst = {} /\ OwnBodies # {}
  /\ wDeferred' = TRUE
  /\ UNCHANGED <<rec, log, committed, floor, dhome, homeOf, copyOf, mv, uninst, want, wtx,
                 txCount, crashes, moves, boot, wLeftoverMove, wCrashCopied, wCrashSealed,
                 wReplayAfterMove>>

\* ------------------------------------------------------------ crash + recovery
\* RAM is lost. The selected homes are dhome: unsealed copies are abandoned
\* (freed), and a sealed move finishes retiring its old homes. Home repair
\* by object identity into the selected home, before any read:
\*   Undo: the oldest uncommitted live image of o not superseded by a later
\*         committed image of o;
\*   Redo: the newest committed image of o, if its body is live;
\* both only for entries after the selected seal's cut (FloorOk).
FloorOk(e) == BugNoCut \/ e.tx > floor
Superseded(e) == \E x \in log : x.o = e.o /\ x.tx > e.tx /\ x.tx \in committed
UndoImg(o) == {e \in log : e.kind = "undo" /\ e.o = o /\ e.live /\ e.tx \notin committed
                            /\ ~Superseded(e) /\ FloorOk(e)}
RedoImg(o) == {e \in log : e.kind = "redo" /\ e.o = o /\ e.tx \in committed /\ FloorOk(e)}
Repair(o) ==
  IF Scheme = "Undo"
  THEN IF UndoImg(o) = {} THEN {} ELSE {MaxBy(UndoImg(o), LAMBDA x : 0 - x.tx)}
  ELSE IF RedoImg(o) = {} THEN {}
       ELSE LET e == MaxBy(RedoImg(o), LAMBDA x : x.tx) IN IF e.live THEN {e} ELSE {}
Recovered1 ==
  [l \in Locs |->
     IF rec[l].st = "copy" THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = "none"]
     ELSE IF mv = "sealed" /\ OldHome(l)
     THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = "none"]
     ELSE rec[l]]
Crash ==
  /\ crashes < MaxCrashes
  /\ LET r == Recovered1 IN
       rec' = [l \in Locs |->
                 IF \E o \in Objs : dhome[o].l = l /\ Repair(o) # {}
                 THEN LET o == CHOOSE o \in Objs : dhome[o].l = l IN
                      [r[l] EXCEPT !.pay = (CHOOSE e \in Repair(o) : TRUE).pay]
                 ELSE r[l]]
  /\ homeOf' = dhome
  /\ copyOf' = [o \in Objs |-> Null]
  /\ moves' = IF mv = "sealed" THEN moves + 1 ELSE moves
  /\ mv' = "none" /\ uninst' = {} /\ wtx' = NoTx
  /\ crashes' = crashes + 1 /\ boot' = txCount
  /\ wCrashCopied' = (wCrashCopied \/ mv = "copied")
  /\ wCrashSealed' = (wCrashSealed \/ mv = "sealed")
  /\ wReplayAfterMove' = (wReplayAfterMove \/ (floor > 0 /\ \E o \in Objs : Repair(o) # {}))
  /\ UNCHANGED <<log, committed, floor, dhome, want, txCount, wLeftoverMove, wDeferred>>

\* ------------------------------------------------------------ spec
Next ==
  \/ \E o \in Objs, t \in Objs \cup {"null"} : Begin(o, t)
  \/ LogImage \/ WriteHome \/ Lp \/ Finish \/ Install \/ RetireImage
  \/ MoveCopy \/ MoveSeal \/ MoveRetire \/ NoteDeferred \/ Crash

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ invariants
TypeOK ==
  /\ \A l \in Locs : rec[l].st \in {"free", "live", "copy"} /\ rec[l].g \in Gens
  /\ \A o \in Objs : homeOf[o] \in Words /\ dhome[o] \in Words
  /\ mv \in {"none", "copied", "sealed"}

\* With no commit in flight and no epoch running, every object's home resolves
\* to its own record, and its current read is its newest committed value
\* whose reference word names the target's current home.
CurrentReadCorrect ==
  (wtx.ph = "none" /\ mv = "none") =>
    \A o \in Objs :
      /\ Resolves(homeOf[o]) /\ rec[homeOf[o].l].obj = o
      /\ DecodeWord(CurrentPay(o).ref) = want[o].ref
      /\ CurrentPay(o).val = want[o].val
      /\ CurrentPay(o).ref # Null => CurrentPay(o).ref = homeOf[rec[CurrentPay(o).ref.l].obj]

\* Witnesses (expected violated: the scenario is reachable).
NoLeftoverAtMove == ~wLeftoverMove
NoCrashCopied == ~wCrashCopied
NoCrashSealed == ~wCrashSealed
NoReplayAfterMove == ~wReplayAfterMove
NoDeferredMove == ~wDeferred
=============================================================================
