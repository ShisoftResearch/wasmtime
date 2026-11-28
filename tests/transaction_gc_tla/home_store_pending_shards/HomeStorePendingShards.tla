----------------------- MODULE HomeStorePendingShards -----------------------
(***************************************************************************)
(* The pending-shard bits of the home version store (`PendingShards` in    *)
(* `crates/wasmtime/src/runtime/transaction/home_versions.rs`): the two    *)
(* store-wide sweeps (`advance_all`, `collapsed_chain_candidates`) visit   *)
(* only the shards whose bit is set.  The question is whether a set/clear  *)
(* race can lose a shard that holds work, so that the store keeps an       *)
(* uninstalled Redo image or a collapsed chain after the last drain.       *)
(*                                                                         *)
(* Each writer owns one object.  A chain is abstracted to its length       *)
(* class: no chain, a chain with `img[w] > 0` uninstalled images (length   *)
(* `img + 1`, an advance candidate), or a single committed entry           *)
(* (`single[w]`, a release candidate).  A writer opens its snapshot,       *)
(* registers an image under the shard write lock, unlocks, and finishes    *)
(* its snapshot, which requests the install service (MVCC Redo: the        *)
(* committer's own snapshot holds its image back, so its install always    *)
(* waits for a drain).  A long reader `R` blocks every install and         *)
(* release while open (the snapshot horizon) and requests a drain when it  *)
(* ends.  Drainers take the request (one flag, coalescing), load the       *)
(* advance mask once, visit each set shard under its read lock, clear the  *)
(* bit when the shard has no candidate, then install each candidate under  *)
(* the write lock (marking the release bit), then do the same for the      *)
(* release mask and release what `R` allows.                               *)
(*                                                                         *)
(* `Variant` selects the design ("safe") or a broken one; see the cfgs.    *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Writers, Drainers, Commits, MaxSessions, Variant

\* Writers 1 and 2 share shard 1, writer 3 is alone in shard 2.
Shards == {1, 2}
ShardOf(w) == IF w = 3 THEN 2 ELSE 1
\* Writer 2 commits `Commits` times (it re-registers in shard 1 after a sweep
\* may have cleared its bit); writers 1 and 3 once, to bound the state space.
CommitsOf(w) == IF w = 2 THEN Commits ELSE 1

NONE == 0  \* no writer holds the lock (writers are 1..3)

VARIABLES
  img, single,          \* per writer's object
  advBit, relBit,       \* per shard
  wlock, rlock,         \* per shard: write holder, read holders
  req,                  \* install service requested
  own,                  \* the writer's own snapshot is open
  ropen, sessions,      \* the long reader
  wpc, done,            \* writers
  dpc, todo, cur, cands,\* drainers
  busy,                 \* per drainer: this sweep skipped a held shard or candidate
  skipped               \* history: some drain skipped a shard (witness)

vars == <<img, single, advBit, relBit, wlock, rlock, req, own, ropen, sessions,
          wpc, done, dpc, todo, cur, cands, busy, skipped>>

AdvWork(s) == \E w \in Writers : ShardOf(w) = s /\ img[w] > 0
RelWork(s) == \E w \in Writers : ShardOf(w) = s /\ single[w]
Installable(w) == ~own[w] /\ ~ropen
WriteFree(s) == wlock[s] = NONE /\ rlock[s] = {}

Init ==
  /\ img = [w \in Writers |-> 0]
  /\ single = [w \in Writers |-> FALSE]
  /\ advBit = [s \in Shards |-> FALSE]
  /\ relBit = [s \in Shards |-> FALSE]
  /\ wlock = [s \in Shards |-> NONE]
  /\ rlock = [s \in Shards |-> {}]
  /\ req = FALSE
  /\ own = [w \in Writers |-> FALSE]
  /\ ropen = FALSE
  /\ sessions = 0
  /\ wpc = [w \in Writers |-> "idle"]
  /\ done = [w \in Writers |-> 0]
  /\ dpc = [d \in Drainers |-> "idle"]
  /\ todo = [d \in Drainers |-> {}]
  /\ cur = [d \in Drainers |-> CHOOSE s \in Shards : TRUE]
  /\ cands = [d \in Drainers |-> {}]
  /\ busy = [d \in Drainers |-> FALSE]
  /\ skipped = FALSE

---------------------------------------------------------------------------
(* Writers *)

\* Begin: open the own snapshot.  `bad_mark_before_lock` sets the bit here,
\* before the write lock.
WBegin(w) ==
  /\ wpc[w] = "idle" /\ done[w] < CommitsOf(w)
  /\ own' = [own EXCEPT ![w] = TRUE]
  /\ advBit' = IF Variant = "bad_mark_before_lock"
                 THEN [advBit EXCEPT ![ShardOf(w)] = TRUE] ELSE advBit
  /\ wpc' = [wpc EXCEPT ![w] = "lock"]
  /\ UNCHANGED <<img, single, relBit, wlock, rlock, req, ropen, sessions, done,
                 dpc, todo, cur, cands, busy, skipped>>

\* `write_shard(index, ShardWork::GROWS)`: the bit is set once the lock is held.
WLock(w) ==
  /\ wpc[w] = "lock" /\ WriteFree(ShardOf(w))
  /\ wlock' = [wlock EXCEPT ![ShardOf(w)] = w]
  /\ advBit' = IF Variant \in {"bad_mark_before_lock", "redundant_mark_after_unlock"}
                 THEN advBit ELSE [advBit EXCEPT ![ShardOf(w)] = TRUE]
  /\ wpc' = [wpc EXCEPT ![w] = "reg"]
  /\ UNCHANGED <<img, single, relBit, rlock, req, own, ropen, sessions, done,
                 dpc, todo, cur, cands, busy, skipped>>

\* `register_after_image_at`: push an image (the chain is no longer single).
WRegister(w) ==
  /\ wpc[w] = "reg"
  /\ img' = [img EXCEPT ![w] = @ + 1]
  /\ single' = [single EXCEPT ![w] = FALSE]
  /\ wpc' = [wpc EXCEPT ![w] = "unlock"]
  /\ UNCHANGED <<advBit, relBit, wlock, rlock, req, own, ropen, sessions, done,
                 dpc, todo, cur, cands, busy, skipped>>

WUnlock(w) ==
  /\ wpc[w] = "unlock"
  /\ wlock' = [wlock EXCEPT ![ShardOf(w)] = NONE]
  /\ wpc' = [wpc EXCEPT ![w] = IF Variant = "redundant_mark_after_unlock"
                                  THEN "markafter" ELSE "finish"]
  /\ UNCHANGED <<img, single, advBit, relBit, rlock, req, own, ropen, sessions,
                 done, dpc, todo, cur, cands, busy, skipped>>

\* `redundant_mark_after_unlock`: the bit is set after the write lock is
\* released (sound: a clear needs the read lock and would see the image).
WMarkAfter(w) ==
  /\ wpc[w] = "markafter"
  /\ advBit' = [advBit EXCEPT ![ShardOf(w)] = TRUE]
  /\ wpc' = [wpc EXCEPT ![w] = "finish"]
  /\ UNCHANGED <<img, single, relBit, wlock, rlock, req, own, ropen, sessions,
                 done, dpc, todo, cur, cands, busy, skipped>>

\* The own publish could not install (its own snapshot is open), so the
\* snapshot's finish requests the install service (`advance_in_place`, gated
\* on the store holding an image, which it does: the writer's own).
WFinish(w) ==
  /\ wpc[w] = "finish"
  /\ own' = [own EXCEPT ![w] = FALSE]
  /\ req' = IF \E x \in Writers : img[x] > 0 THEN TRUE ELSE req
  /\ done' = [done EXCEPT ![w] = @ + 1]
  /\ wpc' = [wpc EXCEPT ![w] = "idle"]
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, rlock, ropen, sessions,
                 dpc, todo, cur, cands, busy, skipped>>

---------------------------------------------------------------------------
(* The long reader (an older snapshot; also stands for the GC pin). *)

RBegin ==
  /\ ~ropen /\ sessions < MaxSessions
  /\ ropen' = TRUE /\ sessions' = sessions + 1
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, rlock, req, own, wpc, done,
                 dpc, todo, cur, cands, busy, skipped>>

REnd ==
  /\ ropen
  /\ ropen' = FALSE /\ req' = TRUE
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, rlock, own, sessions, wpc,
                 done, dpc, todo, cur, cands, busy, skipped>>

---------------------------------------------------------------------------
(* Drainers: `service_home_installs` = `drain_installs_with` (advance sweep)
   then `release_collapsed_in_place_chains_of` (release sweep). *)

DTake(d) ==
  /\ dpc[d] = "idle" /\ req
  /\ req' = FALSE
  /\ todo' = [todo EXCEPT ![d] = {s \in Shards : advBit[s]}]
  /\ skipped' = (skipped \/ \E s \in Shards : ~advBit[s])
  /\ busy' = [busy EXCEPT ![d] = FALSE]
  /\ dpc' = [dpc EXCEPT ![d] = "ascan"]
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, rlock, own, ropen, sessions,
                 wpc, done, cur, cands>>

\* A shard another thread holds is waited for (`SweepWait::Every`) or skipped
\* (`SweepWait::SkipBusy`): its bit stays, and at the end of the advance
\* sweep a sweep that skipped anything requests the install service again
\* (`after_sweep_skipped`); `bad_skip_without_request` does not.
DAScan(d) ==
  /\ dpc[d] = "ascan"
  /\ IF todo[d] = {}
       THEN /\ todo' = [todo EXCEPT ![d] = {s \in Shards : relBit[s]}]
            /\ req' = IF busy[d] /\ Variant # "bad_skip_without_request" THEN TRUE ELSE req
            /\ dpc' = [dpc EXCEPT ![d] = "rscan"]
            /\ UNCHANGED <<rlock, cur, busy>>
       ELSE \E s \in todo[d] :
              \/ /\ wlock[s] = NONE
                 /\ rlock' = [rlock EXCEPT ![s] = @ \cup {d}]
                 /\ cur' = [cur EXCEPT ![d] = s]
                 /\ todo' = [todo EXCEPT ![d] = @ \ {s}]
                 /\ dpc' = [dpc EXCEPT ![d] = "alook"]
                 /\ UNCHANGED <<req, busy>>
              \/ /\ wlock[s] # NONE
                 /\ todo' = [todo EXCEPT ![d] = @ \ {s}]
                 /\ busy' = [busy EXCEPT ![d] = TRUE]
                 /\ UNCHANGED <<rlock, cur, dpc, req>>
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, own, ropen, sessions,
                 wpc, done, cands, skipped>>

\* Under the read lock: the candidates; the safe design clears the bit here
\* when there are none.
DALook(d) ==
  /\ dpc[d] = "alook"
  /\ LET c == {w \in Writers : ShardOf(w) = cur[d] /\ img[w] > 0} IN
       /\ cands' = [cands EXCEPT ![d] = c]
       /\ advBit' = IF c = {} /\ Variant \notin {"bad_clear_after_unlock", "bad_clear_after_install"}
                      THEN [advBit EXCEPT ![cur[d]] = FALSE] ELSE advBit
  /\ dpc' = [dpc EXCEPT ![d] = "aunlock"]
  /\ UNCHANGED <<img, single, relBit, wlock, rlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, busy, skipped>>

DAUnlock(d) ==
  /\ dpc[d] = "aunlock"
  /\ rlock' = [rlock EXCEPT ![cur[d]] = @ \ {d}]
  /\ dpc' = [dpc EXCEPT ![d] = IF Variant = "bad_clear_after_unlock" /\ cands[d] = {}
                                  THEN "aclear" ELSE "ainstall"]
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, cands, busy, skipped>>

\* `bad_clear_after_unlock`: the clear decided under the lock happens after it.
DAClear(d) ==
  /\ dpc[d] = "aclear"
  /\ advBit' = [advBit EXCEPT ![cur[d]] = FALSE]
  /\ dpc' = [dpc EXCEPT ![d] = "ainstall"]
  /\ UNCHANGED <<img, single, relBit, wlock, rlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, cands, busy, skipped>>

\* `advance_key` (write section, `ShardWork::SHRINKS`): install if nothing
\* holds the image back; the chain becomes single and the release bit is set.
\* `bad_clear_after_install` clears the shard's bit once its candidates are
\* done, without looking again.
DAInstall(d) ==
  /\ dpc[d] = "ainstall"
  /\ IF cands[d] = {}
       THEN /\ advBit' = IF Variant = "bad_clear_after_install"
                           THEN [advBit EXCEPT ![cur[d]] = FALSE] ELSE advBit
            /\ dpc' = [dpc EXCEPT ![d] = "ascan"]
            /\ UNCHANGED <<img, single, relBit, cands>>
            /\ UNCHANGED busy
       ELSE \E w \in cands[d] :
              \/ /\ WriteFree(cur[d])
                 /\ IF img[w] > 0 /\ Installable(w)
                      THEN /\ img' = [img EXCEPT ![w] = 0]
                           /\ single' = [single EXCEPT ![w] = TRUE]
                      ELSE UNCHANGED <<img, single>>
                 /\ relBit' = IF Variant = "bad_no_release_mark"
                                THEN relBit ELSE [relBit EXCEPT ![cur[d]] = TRUE]
                 /\ cands' = [cands EXCEPT ![d] = @ \ {w}]
                 /\ UNCHANGED <<advBit, dpc, busy>>
              \* `advance_key_in_sweep` under `SkipBusy`: the candidate's shard
              \* is held (`try_write` fails), so it is skipped.
              \/ /\ ~WriteFree(cur[d])
                 /\ cands' = [cands EXCEPT ![d] = @ \ {w}]
                 /\ busy' = [busy EXCEPT ![d] = TRUE]
                 /\ UNCHANGED <<img, single, relBit, advBit, dpc>>
  /\ UNCHANGED <<wlock, rlock, req, own, ropen, sessions, wpc, done, todo, cur,
                 skipped>>

\* A held shard is waited for or skipped (no request: its bit stays and the
\* release sweep after the next drain visits it).
DRScan(d) ==
  /\ dpc[d] = "rscan"
  /\ IF todo[d] = {}
       THEN /\ dpc' = [dpc EXCEPT ![d] = "idle"]
            /\ UNCHANGED <<rlock, cur, todo>>
       ELSE \E s \in todo[d] :
              \/ /\ wlock[s] = NONE
                 /\ rlock' = [rlock EXCEPT ![s] = @ \cup {d}]
                 /\ cur' = [cur EXCEPT ![d] = s]
                 /\ todo' = [todo EXCEPT ![d] = @ \ {s}]
                 /\ dpc' = [dpc EXCEPT ![d] = "rlook"]
              \/ /\ wlock[s] # NONE
                 /\ todo' = [todo EXCEPT ![d] = @ \ {s}]
                 /\ UNCHANGED <<rlock, cur, dpc>>
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, req, own, ropen, sessions,
                 wpc, done, cands, busy, skipped>>

\* Under the read lock: the releasable candidates (`stamp <= horizon`, here
\* "R is closed"); the safe design clears the bit only when the shard holds
\* no single-entry chain at all.  `bad_release_clear_on_candidates` clears it
\* when none is releasable now.
DRLook(d) ==
  /\ dpc[d] = "rlook"
  /\ LET singles == {w \in Writers : ShardOf(w) = cur[d] /\ single[w]}
         c == IF ropen THEN {} ELSE singles IN
       /\ cands' = [cands EXCEPT ![d] = c]
       /\ relBit' = IF (Variant = "bad_release_clear_on_candidates" /\ c = {})
                        \/ singles = {}
                      THEN [relBit EXCEPT ![cur[d]] = FALSE] ELSE relBit
  /\ dpc' = [dpc EXCEPT ![d] = "runlock"]
  /\ UNCHANGED <<img, single, advBit, wlock, rlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, busy, skipped>>

DRUnlock(d) ==
  /\ dpc[d] = "runlock"
  /\ rlock' = [rlock EXCEPT ![cur[d]] = @ \ {d}]
  /\ dpc' = [dpc EXCEPT ![d] = "rrelease"]
  /\ UNCHANGED <<img, single, advBit, relBit, wlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, cands, busy, skipped>>

\* `release_collapsed_objects_where` (write section, `ShardWork::KEEPS`):
\* decided again under the write lock.
DRRelease(d) ==
  /\ dpc[d] = "rrelease"
  /\ IF cands[d] = {}
       THEN /\ dpc' = [dpc EXCEPT ![d] = "rscan"]
            /\ UNCHANGED <<single, cands>>
       ELSE \E w \in cands[d] :
              /\ WriteFree(cur[d])
              /\ single' = IF single[w] /\ ~ropen
                             THEN [single EXCEPT ![w] = FALSE] ELSE single
              /\ cands' = [cands EXCEPT ![d] = @ \ {w}]
              /\ UNCHANGED dpc
  /\ UNCHANGED <<img, advBit, relBit, wlock, rlock, req, own, ropen, sessions,
                 wpc, done, todo, cur, busy, skipped>>

---------------------------------------------------------------------------

Next ==
  \/ \E w \in Writers : WBegin(w) \/ WLock(w) \/ WRegister(w) \/ WUnlock(w)
                        \/ WMarkAfter(w) \/ WFinish(w)
  \/ RBegin \/ REnd
  \/ \E d \in Drainers : DTake(d) \/ DAScan(d) \/ DALook(d) \/ DAUnlock(d)
                         \/ DAClear(d) \/ DAInstall(d) \/ DRScan(d) \/ DRLook(d)
                         \/ DRUnlock(d) \/ DRRelease(d)

Spec == Init /\ [][Next]_vars

---------------------------------------------------------------------------
(* Properties *)

TypeOK ==
  /\ img \in [Writers -> 0..Commits]
  /\ single \in [Writers -> BOOLEAN]
  /\ advBit \in [Shards -> BOOLEAN] /\ relBit \in [Shards -> BOOLEAN]
  /\ req \in BOOLEAN /\ ropen \in BOOLEAN
  /\ busy \in [Drainers -> BOOLEAN]

\* The `PendingShards` invariant: with no write section of a shard running,
\* its work implies its bits.
PendingCoversWork ==
  \A s \in Shards : wlock[s] = NONE =>
      /\ (AdvWork(s) => advBit[s])
      /\ (RelWork(s) => relBit[s])

\* Nothing is running and nothing is requested: the store must hold no
\* uninstalled image and no collapsed chain (the last drain saw them all).
Quiescent ==
  /\ \A w \in Writers : wpc[w] = "idle" /\ done[w] = CommitsOf(w)
  /\ ~ropen /\ ~req
  /\ \A d \in Drainers : dpc[d] = "idle"

QuiescentDrained ==
  Quiescent => \A w \in Writers : img[w] = 0 /\ ~single[w]

\* Witness: a drain did skip a shard (the optimisation is exercised).
NoSkippedShard == ~skipped

=============================================================================
