------------------------- MODULE InPlaceOffsetHomes -------------------------
(* In-place object homes (Undo pre-images / Redo delayed install) on
   persistent-offset addressing. References are physical words <<location,
   generation>>; every object has exactly one record, its home, for its whole
   life between moving epochs (design rule D1: an existing object is never
   republished out of place, so no forward cell is ever written). The version
   store is keyed by the home's word. GC reclaims dead homes (one step for the
   offset control path's frame-witness seal and ControlRetire; the location's
   generation is bumped, so a stale word no longer resolves) and an optional
   moving epoch copies every live home to a fresh location and rewrites the
   words. See README.md and
   docs/shisoft/2026-11-20-inplace-offset-design.md. *)
EXTENDS Integers, FiniteSets

CONSTANTS Scheme, Objs, Locs, MaxGen, MaxCommits, MaxCrashes, MaxMoves,
          MaxGcs, MaxPins,
          BugLpBeforePublish,   \* image/commit point do not wait for the promoted record
          BugCacheByCell,       \* a cached home read is validated by "forward cell is null"
          BugMoveKeepsImages,   \* moving epoch admitted with live (unretired) redo image bodies
          BugNoImageFloor,      \* recovery replays images older than the moving seal
          BugMoveUndrained,     \* moving epoch admitted with entries in the version store
          BugMoveWithPin,       \* moving epoch admitted while a snapshot / E pin is open
          BugReclaimIgnoresPins, \* reclamation ignores pins older than E
          BugNoBirthCheck,      \* a snapshot read never checks the record's aux
                                \* birth stamp
          BugStoreFirst,        \* a snapshot read asks the store before the birth stamp
          BugLowPredecessor     \* Undo: a fresh store chain's first pre-image is stamped
                                \* below the home's birth (its predecessor is taken from
                                \* RAM history only, which holds no physical version)

ASSUME Scheme \in {"Undo", "Redo"}

Root == "a"
NoObj == "none"
Inf == 99                         \* pending stamp: newer than every snapshot
Null == [l |-> 0, g |-> 0]        \* the null reference word
Gens == 0..(MaxGen + 1)
Words == {Null} \cup [l : Locs, g : Gens]

VARIABLES
  rec,        \* durable records: [Locs -> [st, g, obj, pay, dur, bst]];
              \* bst: the aux metadata birth stamp (the promoting commit's stamp)
  log,        \* durable image log entries
  committed,  \* durable commit points (transaction ids)
  moveFloor,  \* durable: transactions <= moveFloor precede the selected moving seal
  clock,      \* commit stamp of the newest commit
  hist,       \* ghost: committed history per object, set of [st, ref, val] (object level)
  homeOf,     \* RAM/recovered: the word of each live object's home (Null: none)
  born,       \* objects ever created
  vs,         \* RAM version store: [Words -> set of [lo, hi, pay, tx]]
  shardGen,   \* RAM seqlock generation of the (single) store shard
  wtx,        \* the one in-flight writer (lock-based: one committer at a time)
  txCount, crashes, moves, gcs, pins,
  pin,        \* one reader pinned at a stamp: an MVCC snapshot or the GC E pin
  cache,      \* one cached current read of a home
  badPinRead, staleUse,                       \* violation flags
  wReclaimWithPin, wPromoteInPlace, wReuse,   \* witness flags
  wStoreRead, wCrashAfterMove, wInvisible

vars == <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
          wtx, txCount, crashes, moves, gcs, pins, pin, cache, badPinRead, staleUse,
          wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove,
          wInvisible>>

Word(l) == [l |-> l, g |-> rec[l].g]

\* ------------------------------------------------------------ object level
MaxBy(S, f(_)) == CHOOSE x \in S : \A y \in S : f(y) <= f(x)
ValueAt(o, s) ==
  LET c == {h \in hist[o] : h.st <= s}
  IN IF c = {} THEN [ref |-> NoObj, val |-> 0]
     ELSE LET h == MaxBy(c, LAMBDA x : x.st) IN [ref |-> h.ref, val |-> h.val]
Latest(o) == ValueAt(o, clock)
LatestSt(o) == MaxBy({h.st : h \in hist[o]}, LAMBDA x : x)
RECURSIVE ReachIter(_, _, _)
ReachIter(S, s, n) ==
  IF n = 0 THEN S
  ELSE ReachIter(S \cup ({ValueAt(o, s).ref : o \in S} \ {"null", NoObj}), s, n - 1)
Reach(s) == ReachIter({Root}, s, Cardinality(Objs))
Live == {o \in Objs : homeOf[o] # Null}

\* ------------------------------------------------------------ word level
Resolves(w) == w # Null /\ rec[w.l].st = "live" /\ rec[w.l].g = w.g
DecodeWord(w) == IF w = Null THEN "null"
                 ELSE IF Resolves(w) THEN rec[w.l].obj ELSE "dangling"
Decode(p) == [ref |-> DecodeWord(p.ref), val |-> p.val]
FreeLocs == {l \in Locs : rec[l].st = "free" /\ rec[l].g <= MaxGen}

\* Current read of a home: Redo asks the store first (newest committed image).
Committed(k) == {e \in vs[k] : e.lo # Inf}
CurrentPay(k) ==
  IF Scheme = "Redo" /\ Committed(k) # {}
  THEN MaxBy(Committed(k), LAMBDA e : e.lo).pay
  ELSE rec[k.l].pay

\* Read of word w at stamp s through the store, falling back to the home.
StoreHit(w, s) ==
  IF Scheme = "Undo"
  THEN {e \in vs[w] : e.lo <= s /\ s < e.hi}
  ELSE {e \in vs[w] : e.lo # Inf /\ e.lo <= s}
ReadAt(w, s) ==
  IF StoreHit(w, s) # {} THEN MaxBy(StoreHit(w, s), LAMBDA e : e.lo).pay
  ELSE IF Resolves(w) THEN rec[w.l].pay
  ELSE [ref |-> Null, val |-> 100]          \* the home is gone: a wrong read
\* The snapshot read at the object level (design 2.4, as implemented): a
\* record born after s is not visible at s (no version: ValueAt's [NoObj, 0]);
\* else the store's version at s, else the home. BugStoreFirst asks the store
\* before the birth stamp.
Invisible == [ref |-> NoObj, val |-> 0]
BornAfter(w, s) == ~BugNoBirthCheck /\ rec[w.l].bst > s
SnapshotRead(w, s) ==
  IF ~Resolves(w) THEN Decode(ReadAt(w, s))
  ELSE IF BugStoreFirst /\ StoreHit(w, s) # {} THEN Decode(ReadAt(w, s))
  ELSE IF BornAfter(w, s) THEN Invisible
  ELSE Decode(ReadAt(w, s))

\* Pin predicates. Undo: a pre-image valid on [lo, hi) is needed iff the pin
\* lies inside it. Redo: an image may be installed iff no pin is older.
Needed(e) == pin.on /\ e.lo <= pin.s /\ pin.s < e.hi
MayInstall(e) == e.lo # Inf /\ (~pin.on \/ pin.s >= e.lo)
StoreEmpty == \A k \in Words : vs[k] = {}
InstallsDone == Scheme = "Undo" \/ \A k \in Words : \A e \in vs[k] : ~MayInstall(e)
LiveRedoBodies == {e \in log : e.kind = "redo" /\ e.live}

NoTx == [ph |-> "none", o |-> NoObj, tgt |-> NoObj, promo |-> NoObj, lp |-> 0, tx |-> 0]
NoPin == [on |-> FALSE, s |-> 0, w |-> [o \in Objs |-> Null]]
NoCache == [on |-> FALSE, o |-> NoObj, w |-> Null, pay |-> [ref |-> Null, val |-> 0], tok |-> 0]

\* ------------------------------------------------------------ init
Init ==
  /\ rec = [l \in Locs |->
        IF l = 1 THEN [st |-> "live", g |-> 0, obj |-> Root,
                       pay |-> [ref |-> Null, val |-> 0], dur |-> TRUE, bst |-> 0]
        ELSE [st |-> "free", g |-> 0, obj |-> NoObj,
              pay |-> [ref |-> Null, val |-> 0], dur |-> TRUE, bst |-> 0]]
  /\ log = {} /\ committed = {} /\ moveFloor = 0 /\ clock = 0
  /\ hist = [o \in Objs |-> IF o = Root THEN {[st |-> 0, ref |-> "null", val |-> 0]} ELSE {}]
  /\ homeOf = [o \in Objs |-> IF o = Root THEN [l |-> 1, g |-> 0] ELSE Null]
  /\ born = {Root}
  /\ vs = [k \in Words |-> {}]
  /\ shardGen = 0 /\ wtx = NoTx /\ txCount = 0 /\ crashes = 0 /\ moves = 0
  /\ gcs = 0 /\ pins = 0 /\ pin = NoPin /\ cache = NoCache
  /\ badPinRead = FALSE /\ staleUse = FALSE
  /\ wReclaimWithPin = FALSE /\ wPromoteInPlace = FALSE /\ wReuse = FALSE
  /\ wStoreRead = FALSE /\ wCrashAfterMove = FALSE /\ wInvisible = FALSE

\* ------------------------------------------------------------ the writer
NewPay == [ref |-> IF wtx.tgt = "null" THEN Null
                   ELSE IF wtx.tgt = wtx.promo THEN Word(wtx.lp)
                   ELSE homeOf[wtx.tgt],
           val |-> wtx.tx]
Home == homeOf[wtx.o]
PromoReady == IF wtx.promo = NoObj THEN TRUE ELSE rec[wtx.lp].dur \/ BugLpBeforePublish

\* Begin: the writer locks object o and stages "o.ref := tgt". tgt is null,
\* a reachable object, or a fresh object promoted by this commit (its record
\* is allocated at a reserved offset, not yet durable).
Begin(o, tgt) ==
  /\ wtx.ph = "none" /\ txCount < MaxCommits
  /\ o \in Reach(clock)
  /\ \/ /\ tgt \in Reach(clock) \cup {"null"}
        /\ wtx' = [NoTx EXCEPT !.ph = "begun", !.o = o, !.tgt = tgt, !.tx = txCount + 1]
        /\ UNCHANGED <<rec, wReuse>>
     \/ /\ tgt \in Objs \ born
        /\ \E l \in FreeLocs :
             /\ wtx' = [ph |-> "begun", o |-> o, tgt |-> tgt, promo |-> tgt, lp |-> l,
                        tx |-> txCount + 1]
             \* The record's aux birth stamp is the stamp the commit reserved
             \* before its durable publication (one writer: clock + 1).
             /\ rec' = [rec EXCEPT ![l] = [st |-> "live", g |-> rec[l].g, obj |-> tgt,
                          pay |-> [ref |-> Null, val |-> txCount + 1], dur |-> FALSE,
                          bst |-> clock + 1]]
             /\ wReuse' = (wReuse \/ rec[l].g > 0)
  /\ txCount' = txCount + 1
  /\ UNCHANGED <<log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 crashes, moves, gcs, pins, pin, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wStoreRead, wCrashAfterMove, wInvisible>>

\* The promoted record's publication becomes durable.
Publish ==
  /\ wtx.ph = "begun" /\ wtx.promo # NoObj /\ ~rec[wtx.lp].dur
  /\ rec' = [rec EXCEPT ![wtx.lp].dur = TRUE]
  /\ UNCHANGED <<log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, cache, badPinRead,
                 staleUse, wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead,
                 wCrashAfterMove, wInvisible>>

\* Register the version-store entry (bumping the shard generation) and log the
\* durable image: Undo the before-image, Redo the after-image.
LogImage ==
  /\ wtx.ph = "begun" /\ PromoReady
  /\ LET pay == IF Scheme = "Undo" THEN rec[Home.l].pay ELSE NewPay
         e == IF Scheme = "Undo"
              THEN [lo |-> IF BugLowPredecessor /\ vs[Home] = {} THEN 0 ELSE LatestSt(wtx.o),
                    hi |-> Inf, pay |-> pay, tx |-> wtx.tx]
              ELSE [lo |-> Inf, hi |-> Inf, pay |-> pay, tx |-> wtx.tx]
     IN /\ vs' = [vs EXCEPT ![Home] = @ \cup {e}]
        /\ log' = log \cup {[tx |-> wtx.tx, o |-> wtx.o, w |-> Home, pay |-> pay,
                             kind |-> IF Scheme = "Undo" THEN "undo" ELSE "redo",
                             live |-> TRUE]}
  /\ shardGen' = shardGen + 1
  /\ wtx' = [wtx EXCEPT !.ph = IF Scheme = "Undo" THEN "logged" ELSE "ready"]
  /\ UNCHANGED <<rec, committed, moveFloor, clock, hist, homeOf, born, txCount, crashes,
                 moves, gcs, pins, pin, cache, badPinRead, staleUse, wReclaimWithPin,
                 wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* Undo: overwrite the home before the commit point (entry already registered).
WriteHome ==
  /\ Scheme = "Undo" /\ wtx.ph = "logged"
  /\ rec' = [rec EXCEPT ![Home.l].pay = NewPay]
  /\ wtx' = [wtx EXCEPT !.ph = "ready"]
  /\ UNCHANGED <<log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 txCount, crashes, moves, gcs, pins, pin, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* The commit point: durable commit bit, then the stamp is published.
Lp ==
  /\ wtx.ph = "ready" /\ PromoReady
  /\ committed' = committed \cup {wtx.tx}
  /\ clock' = clock + 1
  /\ hist' = [o \in Objs |->
        IF o = wtx.o THEN hist[o] \cup {[st |-> clock + 1, ref |-> wtx.tgt, val |-> wtx.tx]}
        ELSE IF o = wtx.promo THEN {[st |-> clock + 1, ref |-> "null", val |-> wtx.tx]}
        ELSE hist[o]]
  /\ homeOf' = IF wtx.promo # NoObj THEN [homeOf EXCEPT ![wtx.promo] = Word(wtx.lp)]
               ELSE homeOf
  /\ born' = IF wtx.promo # NoObj THEN born \cup {wtx.promo} ELSE born
  /\ vs' = [vs EXCEPT ![Home] = {IF e.tx = wtx.tx
                                  THEN IF Scheme = "Undo" THEN [e EXCEPT !.hi = clock + 1]
                                       ELSE [e EXCEPT !.lo = clock + 1, !.hi = Inf]
                                  ELSE e : e \in @}]
  /\ wtx' = [wtx EXCEPT !.ph = "lp"]
  /\ wPromoteInPlace' = (wPromoteInPlace \/ wtx.promo # NoObj)
  /\ UNCHANGED <<rec, log, moveFloor, shardGen, txCount, crashes, moves, gcs,
                 pins, pin, cache, badPinRead, staleUse, wReclaimWithPin, wReuse,
                 wStoreRead, wCrashAfterMove, wInvisible>>

\* End of the commit: Undo retires its image body; the lock is released.
Finish ==
  /\ wtx.ph = "lp"
  /\ log' = IF Scheme = "Undo"
            THEN {IF e.tx = wtx.tx THEN [e EXCEPT !.live = FALSE] ELSE e : e \in log}
            ELSE log
  /\ wtx' = NoTx
  /\ UNCHANGED <<rec, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 txCount, crashes, moves, gcs, pins, pin, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* ------------------------------------------------------------ version store
\* Undo: drop pre-images no pin needs.
Advance ==
  /\ Scheme = "Undo"
  /\ \E k \in Words : \E e \in vs[k] : e.hi # Inf /\ ~Needed(e)
  /\ vs' = [k \in Words |-> {e \in vs[k] : e.hi = Inf \/ Needed(e)}]
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, cache, badPinRead,
                 staleUse, wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead,
                 wCrashAfterMove, wInvisible>>

\* Redo: install the oldest committed image the pins allow; the home write
\* and the flip are one step under the shard write lock (generation bump).
\* The write checks the home's identity (location generation and object).
Install(k) ==
  /\ Scheme = "Redo"
  /\ Committed(k) # {}
  /\ LET e == MaxBy(Committed(k), LAMBDA x : 0 - x.lo)
     IN /\ MayInstall(e)
        /\ Resolves(k)
        /\ rec' = [rec EXCEPT ![k.l].pay = e.pay]
        /\ vs' = [vs EXCEPT ![k] = @ \ {e}]
  /\ shardGen' = shardGen + 1
  /\ UNCHANGED <<log, committed, moveFloor, clock, hist, homeOf, born, wtx, txCount,
                 crashes, moves, gcs, pins, pin, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* Redo: the owner retires an installed image's body (InstallGroup done).
RetireImage ==
  /\ Scheme = "Redo"
  /\ \E e \in LiveRedoBodies :
       /\ e.tx \in committed
       /\ \A k \in Words : \A x \in vs[k] : x.tx # e.tx
       /\ log' = (log \ {e}) \cup {[e EXCEPT !.live = FALSE]}
  /\ UNCHANGED <<rec, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, cache, badPinRead,
                 staleUse, wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead,
                 wCrashAfterMove, wInvisible>>

\* ------------------------------------------------------------ readers
\* A pinned reader (MVCC snapshot, or the GC marker at E) begins at the visible
\* stamp and holds the words of the objects reachable at it.
PinBegin ==
  /\ ~pin.on /\ pins < MaxPins
  /\ pin' = [on |-> TRUE, s |-> clock,
             w |-> [o \in Objs |-> IF o \in Reach(clock) THEN homeOf[o] ELSE Null]]
  /\ pins' = pins + 1
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

PinRead(o) ==
  /\ pin.on /\ pin.w[o] # Null
  /\ badPinRead' = (badPinRead \/ SnapshotRead(pin.w[o], pin.s) # ValueAt(o, pin.s))
  /\ wStoreRead' = (wStoreRead \/ StoreHit(pin.w[o], pin.s) # {})
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, cache, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wCrashAfterMove, wInvisible>>

\* The pinned reader is handed the current home word of any live object (a
\* host alias from a later transaction), possibly one promoted after its
\* stamp: the read returns the object's value at the stamp, or "not visible".
PinReadAlias(o) ==
  /\ pin.on /\ o \in Live
  /\ badPinRead' = (badPinRead \/ SnapshotRead(homeOf[o], pin.s) # ValueAt(o, pin.s))
  /\ wInvisible' = (wInvisible \/ SnapshotRead(homeOf[o], pin.s) = Invisible)
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, cache, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove>>

PinEnd ==
  /\ pin.on /\ pin' = NoPin
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, cache, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* A current reader (no writer holds the lock) caches o's home read with the
\* shard generation as its validation token, and later reuses it.
CacheRead(o) ==
  /\ wtx.ph = "none" /\ o \in Live /\ ~cache.on
  /\ cache' = [on |-> TRUE, o |-> o, w |-> homeOf[o], pay |-> CurrentPay(homeOf[o]),
               tok |-> shardGen]
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, badPinRead, staleUse,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

CacheValid ==
  /\ Resolves(cache.w)
  /\ IF BugCacheByCell THEN TRUE      \* the forward cell of a home is always null
     ELSE shardGen = cache.tok

UseCache ==
  /\ cache.on /\ wtx.ph = "none" /\ cache.o \in Live
  /\ IF CacheValid
     THEN /\ staleUse' = (staleUse \/ Decode(cache.pay) # Latest(cache.o))
          /\ UNCHANGED cache
     ELSE /\ cache' = NoCache
          /\ UNCHANGED staleUse
  /\ UNCHANGED <<rec, log, committed, moveFloor, clock, hist, homeOf, born, vs, shardGen,
                 wtx, txCount, crashes, moves, gcs, pins, pin, badPinRead,
                 wReclaimWithPin, wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* ------------------------------------------------------------ GC
\* Whole-dead reclamation at a cut E = clock (no commit pending). Safe rule
\* (step 7): every open pin is at or after E; Redo installs every image the
\* pins allow first. Dead homes go: the location's generation is bumped and the
\* object's store chain is forgotten.
Reclaim ==
  /\ wtx.ph = "none" /\ gcs < MaxGcs
  /\ LET dead == Live \ Reach(clock) IN
     /\ dead # {}
     /\ ~pin.on \/ pin.s >= clock \/ BugReclaimIgnoresPins
     /\ InstallsDone
     /\ rec' = [l \in Locs |->
                  IF \E d \in dead : homeOf[d].l = l
                  THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = NoObj]
                  ELSE rec[l]]
     /\ homeOf' = [o \in Objs |-> IF o \in dead THEN Null ELSE homeOf[o]]
     /\ vs' = [k \in Words |-> IF \E d \in dead : homeOf[d] = k THEN {} ELSE vs[k]]
  /\ gcs' = gcs + 1
  /\ wReclaimWithPin' = (wReclaimWithPin \/ pin.on)
  /\ UNCHANGED <<log, committed, moveFloor, clock, hist, born, shardGen, wtx, txCount,
                 crashes, moves, pins, pin, cache, badPinRead, staleUse, wPromoteInPlace,
                 wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* The moving epoch (offset relocation): quiescent. Safe admission: no commit
\* in flight, no pin, the store drained, every redo image body retired. It
\* copies each live home to a fresh location, rewrites the words, selects the
\* new graph with one seal that records the image floor, retires the old
\* locations. (The epoch's own crash points are the existing moving-epoch
\* model's; here the epoch is one step.)
Rewrite(p, f) ==
  [p EXCEPT !.ref = IF Resolves(p.ref) /\ rec[p.ref.l].obj \in DOMAIN f
                    THEN [l |-> f[rec[p.ref.l].obj], g |-> rec[f[rec[p.ref.l].obj]].g]
                    ELSE p.ref]
Move ==
  /\ wtx.ph = "none" /\ moves < MaxMoves
  /\ ~pin.on \/ BugMoveWithPin
  /\ StoreEmpty \/ BugMoveUndrained
  /\ LiveRedoBodies = {} \/ BugMoveKeepsImages
  /\ Cardinality(FreeLocs) >= Cardinality(Live)
  /\ LET f == CHOOSE f \in [Live -> FreeLocs] :
                \A x, y \in Live : x # y => f[x] # f[y]
         newRec == [l \in Locs |->
           IF \E o \in Live : f[o] = l
           THEN LET o == CHOOSE o \in Live : f[o] = l IN
                [st |-> "live", g |-> rec[l].g, obj |-> o,
                 pay |-> Rewrite(rec[homeOf[o].l].pay, f), dur |-> TRUE,
                 bst |-> rec[homeOf[o].l].bst]
           ELSE IF \E o \in Live : homeOf[o].l = l
           THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = NoObj]
           ELSE rec[l]]
     IN /\ rec' = newRec
        /\ homeOf' = [o \in Objs |-> IF o \in Live THEN [l |-> f[o], g |-> rec[f[o]].g]
                                     ELSE Null]
  /\ moveFloor' = txCount
  /\ moves' = moves + 1
  /\ UNCHANGED <<log, committed, clock, hist, born, vs, shardGen, wtx, txCount, crashes,
                 gcs, pins, pin, cache, badPinRead, staleUse, wReclaimWithPin,
                 wPromoteInPlace, wReuse, wStoreRead, wCrashAfterMove, wInvisible>>

\* ------------------------------------------------------------ crash + recovery
\* RAM is lost (store, pin, cache, writer). Recovery:
\* 1. a promoted record that is not durable is lost; a durable one of an
\*    uncommitted transaction is not a publication winner and is abandoned;
\* 2. Undo: a live undo image of an uncommitted transaction is written back
\*    over the home it names, if that home still has its identity;
\* 3. Redo: per object, the newest committed image (above the moving seal's
\*    floor) is replayed into the object's recovered home if its body is live.
FloorOk(e) == BugNoImageFloor \/ e.tx > moveFloor
Abandon(l) ==
  \/ rec[l].st = "live" /\ ~rec[l].dur
  \/ rec[l].st = "live" /\ wtx.ph # "none" /\ wtx.promo # NoObj /\ l = wtx.lp
     /\ wtx.tx \notin committed
Rec1 == [l \in Locs |-> IF Abandon(l)
                         THEN [rec[l] EXCEPT !.st = "free", !.g = @ + 1, !.obj = NoObj,
                                             !.dur = TRUE]
                         ELSE rec[l]]
UndoFix(r) ==
  [l \in Locs |->
     LET fix == {e \in log : e.kind = "undo" /\ e.live /\ e.tx \notin committed
                             /\ e.w.l = l /\ r[l].st = "live" /\ r[l].g = e.w.g
                             /\ r[l].obj = e.o}
     IN IF fix = {} THEN r[l] ELSE [r[l] EXCEPT !.pay = (CHOOSE e \in fix : TRUE).pay]]
RedoImg(o) == {e \in log : e.kind = "redo" /\ e.o = o /\ e.tx \in committed /\ FloorOk(e)}
RedoFix(r) ==
  [l \in Locs |->
     IF \E o \in Live : homeOf[o].l = l /\ RedoImg(o) # {}
     THEN LET o == CHOOSE o \in Live : homeOf[o].l = l
              e == MaxBy(RedoImg(o), LAMBDA x : x.tx)
          IN IF e.live THEN [r[l] EXCEPT !.pay = e.pay] ELSE r[l]
     ELSE r[l]]
Crash ==
  /\ crashes < MaxCrashes
  /\ rec' = IF Scheme = "Undo" THEN UndoFix(Rec1) ELSE RedoFix(Rec1)
  /\ log' = {IF e.kind = "undo" /\ e.tx \notin committed THEN [e EXCEPT !.live = FALSE]
             ELSE e : e \in log}
  /\ vs' = [k \in Words |-> {}]
  /\ wtx' = NoTx /\ pin' = NoPin /\ cache' = NoCache
  /\ crashes' = crashes + 1
  /\ wCrashAfterMove' = (wCrashAfterMove \/ moves > 0)
  /\ UNCHANGED <<committed, moveFloor, clock, hist, homeOf, born, shardGen, txCount,
                 moves, gcs, pins, badPinRead, staleUse, wReclaimWithPin,
                 wPromoteInPlace, wReuse, wStoreRead, wInvisible>>

\* ------------------------------------------------------------ spec
Next ==
  \/ \E o \in Objs, t \in Objs \cup {"null"} : Begin(o, t)
  \/ Publish \/ LogImage \/ WriteHome \/ Lp \/ Finish
  \/ Advance \/ \E k \in Words : Install(k) \/ RetireImage
  \/ PinBegin \/ (\E o \in Objs : PinRead(o)) \/ (\E o \in Objs : PinReadAlias(o)) \/ PinEnd
  \/ \E o \in Objs : CacheRead(o) \/ UseCache
  \/ Reclaim \/ Move \/ Crash

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ invariants
TypeOK ==
  /\ \A l \in Locs : rec[l].st \in {"free", "live"} /\ rec[l].g \in Gens
  /\ \A o \in Objs : homeOf[o] \in Words
  /\ wtx.ph \in {"none", "begun", "logged", "ready", "lp"}

\* With no commit in flight, every live object's home resolves to its own
\* record, and a current read (Redo: store first) returns its newest committed
\* value with every reference word resolving to the referenced object's home.
CurrentReadCorrect ==
  wtx.ph = "none" =>
    \A o \in Live :
      /\ Resolves(homeOf[o]) /\ rec[homeOf[o].l].obj = o
      /\ Decode(CurrentPay(homeOf[o])) = Latest(o)
      /\ LET w == CurrentPay(homeOf[o]).ref
         IN w # Null => w = homeOf[rec[w.l].obj]

\* A pinned read (snapshot / E view) returns the value at the pin's stamp.
PinnedReadCorrect == ~badPinRead

\* A cached home read is reused only while it is still the newest value.
CachedReadFresh == ~staleUse

\* Every store chain belongs to a live home (no orphaned versions).
StoreKeysAreHomes == \A k \in Words : vs[k] # {} => \E o \in Live : homeOf[o] = k

\* Witnesses (expected to be violated: the scenario is reachable).
NoReclaimWithPin == ~wReclaimWithPin
NoPromoteInPlace == ~wPromoteInPlace
NoLocationReuse == ~wReuse
NoStoreRead == ~wStoreRead
NoCrashAfterMove == ~wCrashAfterMove
NoInvisibleRead == ~wInvisible
=============================================================================
