---------------------------- MODULE MvccDomainShards ----------------------------
(***************************************************************************)
(* MVCC version chains ("domains") sharded by key                          *)
(* (crates/wasmtime/src/runtime/transaction/mvcc/domains.rs, gc.rs).       *)
(*                                                                         *)
(* Each key's chain lives in one shard, behind that shard's mutex. A       *)
(* commit's prepare locks the shards of all its keys in ascending order,   *)
(* appends a pending version to every key (creating a chain from the       *)
(* current record when the key has none), and releases them. A snapshot    *)
(* read locks the key's shard, reads the visible version, or, when the key *)
(* has no chain, reads the current record before unlocking. Certification  *)
(* holds exclusive permits on the write set and compares each key's newest *)
(* committed stamp with the snapshot. Pruning captures the coordinator's   *)
(* horizon, then prunes one shard under its lock. A full rebase (GC        *)
(* barrier: no snapshot, no pending commit) locks every shard in ascending *)
(* order, validates current records and clears every chain. An aborted     *)
(* commit restores its current records, then removes its versions one      *)
(* shard at a time.                                                        *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS BugLazyOrder,             \* control: lock each key's shard in append order
          BugMissingShard,          \* control: the shard set omits the last key's shard
          BugPruneIgnoresSnapshots, \* control: prune at the visible timestamp
          MaxReads, MaxPrunes, MaxAborts

None == "none"
Keys == {"a", "b", "c", "d"}
Shards == {1, 2}
ShardOf == [k \in Keys |-> IF k \in {"a", "d"} THEN 1 ELSE 2]
Writers == {"w1", "w2", "w3"}
\* Keys in the order the commit appends them. w1 and w2 are disjoint and
\* each spans both shards, in opposite key order; w3 conflicts with w1 on b.
WriteSeq == [w \in Writers |-> CASE w = "w1" -> <<"a", "b">>
                                 [] w = "w2" -> <<"c", "d">>
                                 [] w = "w3" -> <<"b">>]
KeysOf(w) == {WriteSeq[w][i] : i \in 1..Len(WriteSeq[w])}
Reader == "r1"

Min(S) == CHOOSE x \in S : \A y \in S : x <= y

VARIABLES clock, baseline, owner, permit, chain, cur, hist,
          rec, ts, wpc, wsnap, held, pred, rmv, aborts,
          rpc, rsnap, rkey, rres, reads,
          ppc, ph, prunes,
          gpc, gheld, gcActive, rebases

vars == <<clock, baseline, owner, permit, chain, cur, hist,
          rec, ts, wpc, wsnap, held, pred, rmv, aborts,
          rpc, rsnap, rkey, rres, reads, ppc, ph, prunes,
          gpc, gheld, gcActive, rebases>>

(* A chain entry is [id |-> writer or "B" (a baseline entry), st |-> stamp *)
(* of a baseline entry, v |-> value], newest first.                        *)
Committed(e) == e.id = "B" \/ rec[e.id] = "committed"
EntryTs(e) == IF e.id = "B" THEN e.st ELSE ts[e.id]
CommittedIdx(ch) == {i \in 1..Len(ch) : Committed(ch[i])}
VisibleIdx(ch, s) == {i \in CommittedIdx(ch) : EntryTs(ch[i]) <= s}
Visible(ch, s) == IF VisibleIdx(ch, s) = {} THEN "NOVIS" ELSE ch[Min(VisibleIdx(ch, s))].v
\* latest_committed_timestamp: the newest committed stamp, else the baseline.
NewestTs(ch) == IF CommittedIdx(ch) = {} THEN baseline ELSE EntryTs(ch[Min(CommittedIdx(ch))])
NewestVal(ch) == ch[Min(CommittedIdx(ch))].v

\* Ghost history: the committed value of k at snapshot s.
ValueAt(k, s) == LET I == {i \in 1..Len(hist[k]) : hist[k][i].t <= s}
                 IN hist[k][CHOOSE i \in I : \A j \in I : j <= i].v

RECURSIVE PruneSeq(_, _, _)
\* VersionChain::prune_for_horizon: keep pending/aborted entries, every
\* entry newer than h, and the newest committed entry at or below h.
PruneSeq(ch, h, kept) ==
    IF ch = <<>> THEN <<>>
    ELSE LET e == Head(ch) IN
         IF ~Committed(e) \/ EntryTs(e) > h THEN <<e>> \o PruneSeq(Tail(ch), h, kept)
         ELSE IF ~kept THEN <<e>> \o PruneSeq(Tail(ch), h, TRUE)
         ELSE PruneSeq(Tail(ch), h, kept)

WriterActive(w) == wpc[w] \notin {"idle", "done"}
Snapshots == {wsnap[w] : w \in {x \in Writers : WriterActive(x)}}
             \cup (IF rpc \notin {"idle", "done"} THEN {rsnap} ELSE {})
Horizon == Min(Snapshots \cup {clock})
Pending == {w \in Writers : rec[w] = "pending"}

\* The shards a prepare locks (DomainShardSet).
Need(w) == IF BugMissingShard
           THEN {ShardOf[WriteSeq[w][i]] : i \in 1..(Len(WriteSeq[w]) - 1)}
           ELSE {ShardOf[k] : k \in KeysOf(w)}
\* Ascending order, or (control) the shard of the first key not yet locked.
NextShard(w) ==
    LET need == Need(w) \ held[w] IN
    IF BugLazyOrder
    THEN ShardOf[WriteSeq[w][Min({i \in 1..Len(WriteSeq[w]) : ShardOf[WriteSeq[w][i]] \in need})]]
    ELSE Min(need)

Init ==
    /\ clock = 0 /\ baseline = 0
    /\ owner = [s \in Shards |-> None]
    /\ permit = [k \in Keys |-> None]
    /\ chain = [k \in Keys |-> <<>>]
    /\ cur = [k \in Keys |-> "v0"]
    /\ hist = [k \in Keys |-> <<[t |-> 0, v |-> "v0"]>>]
    /\ rec = [w \in Writers |-> None] /\ ts = [w \in Writers |-> 0]
    /\ wpc = [w \in Writers |-> "idle"] /\ wsnap = [w \in Writers |-> 0]
    /\ held = [w \in Writers |-> {}]
    /\ pred = [w \in Writers |-> [k \in Keys |-> "v0"]]
    /\ rmv = [w \in Writers |-> 1] /\ aborts = 0
    /\ rpc = "idle" /\ rsnap = 0 /\ rkey = "a" /\ rres = "v0" /\ reads = 0
    /\ ppc = "idle" /\ ph = 0 /\ prunes = 0
    /\ gpc = "idle" /\ gheld = {} /\ gcActive = FALSE /\ rebases = 0

WUnchanged == UNCHANGED <<rpc, rsnap, rkey, rres, reads, ppc, ph, prunes,
                          gpc, gheld, gcActive, rebases>>

\* begin_snapshot (refused while GC holds its barrier).
WBegin(w) ==
    /\ wpc[w] = "idle" /\ ~gcActive
    /\ wpc' = [wpc EXCEPT ![w] = "begun"] /\ wsnap' = [wsnap EXCEPT ![w] = clock]
    /\ UNCHANGED <<clock, baseline, owner, permit, chain, cur, hist, rec, ts, held,
                   pred, rmv, aborts>>
    /\ WUnchanged

\* Certification permits (exclusive on the write set), first-committer-wins
\* check per key, then register_pending_commit.
WCertify(w) ==
    /\ wpc[w] = "begun" /\ ~gcActive
    /\ \A k \in KeysOf(w) : permit[k] = None
    /\ IF \E k \in KeysOf(w) : NewestTs(chain[k]) > wsnap[w]
       THEN /\ wpc' = [wpc EXCEPT ![w] = "done"]
            /\ UNCHANGED <<permit, rec>>
       ELSE /\ permit' = [k \in Keys |-> IF k \in KeysOf(w) THEN w ELSE permit[k]]
            /\ rec' = [rec EXCEPT ![w] = "pending"]
            /\ wpc' = [wpc EXCEPT ![w] = "locking"]
    /\ UNCHANGED <<clock, baseline, owner, chain, cur, hist, ts, wsnap, held, pred,
                   rmv, aborts>>
    /\ WUnchanged

\* begin_prepare: one shard per step.
WLock(w) ==
    /\ wpc[w] = "locking" /\ Need(w) \ held[w] # {}
    /\ LET s == NextShard(w) IN
       /\ owner[s] = None
       /\ owner' = [owner EXCEPT ![s] = w]
       /\ held' = [held EXCEPT ![w] = @ \cup {s}]
    /\ UNCHANGED <<clock, baseline, permit, chain, cur, hist, rec, ts, wpc, wsnap,
                   pred, rmv, aborts>>
    /\ WUnchanged

\* append_prepared_values under the held shards, then into_values (unlock).
WAppend(w) ==
    /\ wpc[w] = "locking" /\ Need(w) \ held[w] = {}
    /\ chain' = [k \in Keys |->
                   IF k \notin KeysOf(w) THEN chain[k]
                   ELSE IF chain[k] = <<>>
                   THEN <<[id |-> w, st |-> 0, v |-> w], [id |-> "B", st |-> baseline, v |-> cur[k]]>>
                   ELSE <<[id |-> w, st |-> 0, v |-> w]>> \o chain[k]]
    /\ pred' = [pred EXCEPT ![w] = [k \in Keys |->
                   IF k \notin KeysOf(w) THEN "v0"
                   ELSE IF chain[k] = <<>> THEN cur[k] ELSE NewestVal(chain[k])]]
    /\ owner' = [s \in Shards |-> IF s \in held[w] THEN None ELSE owner[s]]
    /\ held' = [held EXCEPT ![w] = {}]
    /\ wpc' = [wpc EXCEPT ![w] = "prepared"]
    /\ UNCHANGED <<clock, baseline, permit, cur, hist, rec, ts, wsnap, rmv, aborts>>
    /\ WUnchanged

\* Abortable install of the current records (after the prepare).
WInstall(w) ==
    /\ wpc[w] = "prepared"
    /\ cur' = [k \in Keys |-> IF k \in KeysOf(w) THEN w ELSE cur[k]]
    /\ wpc' = [wpc EXCEPT ![w] = "installed"]
    /\ UNCHANGED <<clock, baseline, owner, permit, chain, hist, rec, ts, wsnap, held,
                   pred, rmv, aborts>>
    /\ WUnchanged

\* PendingCommitRegistration::publish (coordinator), then permits and
\* snapshot end.
WPublish(w) ==
    /\ wpc[w] = "installed"
    /\ clock' = clock + 1
    /\ ts' = [ts EXCEPT ![w] = clock + 1]
    /\ rec' = [rec EXCEPT ![w] = "committed"]
    /\ hist' = [k \in Keys |-> IF k \in KeysOf(w)
                               THEN Append(hist[k], [t |-> clock + 1, v |-> w])
                               ELSE hist[k]]
    /\ permit' = [k \in Keys |-> IF permit[k] = w THEN None ELSE permit[k]]
    /\ wpc' = [wpc EXCEPT ![w] = "done"]
    /\ UNCHANGED <<baseline, owner, chain, cur, wsnap, held, pred, rmv, aborts>>
    /\ WUnchanged

\* A failure before the decision: abort the record (pending count drops).
WAbort(w) ==
    /\ wpc[w] = "installed" /\ aborts < MaxAborts
    /\ rec' = [rec EXCEPT ![w] = "aborted"]
    /\ aborts' = aborts + 1
    /\ wpc' = [wpc EXCEPT ![w] = "rollback"]
    /\ UNCHANGED <<clock, baseline, owner, permit, chain, cur, hist, ts, wsnap, held,
                   pred, rmv>>
    /\ WUnchanged

\* rollback_mvcc_current_values.
WRollback(w) ==
    /\ wpc[w] = "rollback"
    /\ cur' = [k \in Keys |-> IF k \in KeysOf(w) THEN pred[w][k] ELSE cur[k]]
    /\ wpc' = [wpc EXCEPT ![w] = "removing"]
    /\ UNCHANGED <<clock, baseline, owner, permit, chain, hist, rec, ts, wsnap, held,
                   pred, rmv, aborts>>
    /\ WUnchanged

\* remove_aborted_commit_versions: one shard at a time (lock, remove, unlock).
WRemove(w) ==
    /\ wpc[w] = "removing"
    /\ LET s == rmv[w] IN
       /\ owner[s] = None
       /\ chain' = [k \in Keys |->
                      IF ShardOf[k] = s /\ chain[k] # <<>> /\ chain[k][1].id = w
                      THEN Tail(chain[k]) ELSE chain[k]]
       /\ IF s = 2
          THEN /\ wpc' = [wpc EXCEPT ![w] = "done"]
               /\ permit' = [k \in Keys |-> IF permit[k] = w THEN None ELSE permit[k]]
               /\ rmv' = rmv
          ELSE /\ rmv' = [rmv EXCEPT ![w] = s + 1]
               /\ UNCHANGED <<wpc, permit>>
    /\ UNCHANGED <<clock, baseline, owner, cur, hist, rec, ts, wsnap, held, pred, aborts>>
    /\ WUnchanged

RUnchanged == UNCHANGED <<clock, baseline, permit, chain, cur, hist, rec, ts, wpc,
                          wsnap, held, pred, rmv, aborts, ppc, ph, prunes,
                          gpc, gheld, gcActive, rebases>>

RBegin ==
    /\ rpc = "idle" /\ ~gcActive
    /\ rpc' = "ready" /\ rsnap' = clock
    /\ UNCHANGED <<owner, rkey, rres, reads>>
    /\ RUnchanged

\* read_*: lock the key's shard; a chain answers under the lock.
RLock(k) ==
    /\ rpc = "ready" /\ reads < MaxReads
    /\ owner[ShardOf[k]] = None
    /\ rkey' = k
    /\ IF chain[k] # <<>>
       THEN /\ rres' = Visible(chain[k], rsnap) /\ rpc' = "check"
            /\ UNCHANGED owner
       ELSE /\ owner' = [owner EXCEPT ![ShardOf[k]] = Reader] /\ rpc' = "current"
            /\ UNCHANGED rres
    /\ UNCHANGED <<rsnap, reads>>
    /\ RUnchanged

\* No chain: read the current record, still under the shard lock, then unlock.
RCurrent ==
    /\ rpc = "current"
    /\ rres' = cur[rkey]
    /\ owner' = [owner EXCEPT ![ShardOf[rkey]] = None]
    /\ rpc' = "check"
    /\ UNCHANGED <<rsnap, rkey, reads>>
    /\ RUnchanged

RNext ==
    /\ rpc = "check"
    /\ reads' = reads + 1
    /\ rpc' = IF reads + 1 < MaxReads THEN "ready" ELSE "done"
    /\ UNCHANGED <<owner, rsnap, rkey, rres>>
    /\ RUnchanged

PUnchanged == UNCHANGED <<clock, baseline, owner, permit, cur, hist, rec, ts, wpc, wsnap,
                          held, pred, rmv, aborts, rpc, rsnap, rkey, rres, reads,
                          gpc, gheld, gcActive, rebases>>

\* prune_versions: the horizon from the coordinator first ...
PCapture ==
    /\ ppc = "idle" /\ prunes < MaxPrunes
    /\ ph' = IF BugPruneIgnoresSnapshots THEN clock ELSE Horizon
    /\ ppc' = "captured"
    /\ UNCHANGED <<chain, prunes>>
    /\ PUnchanged

\* ... then one shard under its lock.
PPrune(s) ==
    /\ ppc = "captured" /\ owner[s] = None
    /\ chain' = [k \in Keys |-> IF ShardOf[k] = s THEN PruneSeq(chain[k], ph, FALSE)
                                ELSE chain[k]]
    /\ prunes' = prunes + 1
    /\ ppc' = "idle"
    /\ UNCHANGED ph
    /\ PUnchanged

GUnchanged == UNCHANGED <<clock, permit, cur, hist, rec, ts, wpc, wsnap, held, pred,
                          rmv, aborts, rpc, rsnap, rkey, rres, reads, ppc, ph, prunes>>

\* begin_gc_barrier: no active snapshot, no pending commit.
GBegin ==
    /\ gpc = "idle" /\ rebases < 1 /\ ~gcActive
    /\ Snapshots = {} /\ Pending = {}
    /\ gcActive' = TRUE /\ gpc' = "locking"
    /\ UNCHANGED <<baseline, owner, chain, gheld, rebases>>
    /\ GUnchanged

GLock ==
    /\ gpc = "locking" /\ gheld # Shards
    /\ LET s == Min(Shards \ gheld) IN
       /\ owner[s] = None
       /\ owner' = [owner EXCEPT ![s] = "gc"]
       /\ gheld' = gheld \cup {s}
    /\ UNCHANGED <<baseline, chain, gcActive, gpc, rebases>>
    /\ GUnchanged

\* Validate every current record against the newest committed value (a
\* mismatch fails the rebase), then clear every chain; baseline := visible.
GFinish ==
    /\ gpc = "locking" /\ gheld = Shards
    /\ IF \A k \in Keys : cur[k] = ValueAt(k, clock)
       THEN /\ chain' = [k \in Keys |-> <<>>]
            /\ baseline' = clock
       ELSE UNCHANGED <<chain, baseline>>
    /\ owner' = [s \in Shards |-> None]
    /\ gheld' = {} /\ gcActive' = FALSE /\ gpc' = "done" /\ rebases' = rebases + 1
    /\ GUnchanged

Finished ==
    /\ \A w \in Writers : wpc[w] = "done"
    /\ rpc = "done" /\ ppc = "idle" /\ gpc # "locking"
    /\ UNCHANGED vars

Next ==
    \/ \E w \in Writers : WBegin(w) \/ WCertify(w) \/ WLock(w) \/ WAppend(w)
                          \/ WInstall(w) \/ WPublish(w) \/ WAbort(w) \/ WRollback(w)
                          \/ WRemove(w)
    \/ RBegin \/ (\E k \in Keys : RLock(k)) \/ RCurrent \/ RNext
    \/ PCapture \/ (\E s \in Shards : PPrune(s))
    \/ GBegin \/ GLock \/ GFinish
    \/ Finished

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* Invariants                                                              *)
(***************************************************************************)
\* A snapshot read returns exactly the value committed as of its snapshot.
SnapshotReads == rpc = "check" => rres = ValueAt(rkey, rsnap)

\* First-committer-wins: no committed writer overwrote a version committed
\* after its snapshot.
FirstCommitterWins ==
    \A w1, w2 \in Writers :
        (/\ w1 # w2 /\ rec[w1] = "committed" /\ rec[w2] = "committed"
         /\ KeysOf(w1) \cap KeysOf(w2) # {} /\ ts[w2] < ts[w1])
        => ts[w2] <= wsnap[w1]

\* The newest committed version of every chain is the current record once
\* no writer of that key is between install and publication or rollback.
CurrentIsNewest ==
    \A k \in Keys :
        (\A w \in Writers : k \in KeysOf(w) => wpc[w] \notin {"installed", "rollback"})
        => cur[k] = ValueAt(k, clock)

\* A shard has one owner, and a writer owns only shards it holds.
LocksConsistent ==
    \A s \in Shards : \A w \in Writers : (owner[s] = w) <=> (s \in held[w])

Safe == SnapshotReads /\ FirstCommitterWins /\ CurrentIsNewest /\ LocksConsistent

\* Witnesses (expected to be violated): disjoint commits hold different
\* shards at once, and one prepare holds two shards at once.
NoParallelPrepare ==
    ~(\E w1, w2 \in Writers : w1 # w2 /\ held[w1] # {} /\ held[w2] # {})
NoSpanningPrepare == \A w \in Writers : Cardinality(held[w]) <= 1
=============================================================================
